//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL ordering for indexes without a byte representation of their comparison.
//! All procedure calls run between steps of a detached Storage operation.

use std::{cmp::Ordering, ops::Bound};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    DocId, Value,
};
use uqa_sql::{
    ast::IndexColumnOrder,
    catalog::{
        collations::DEFAULT_COLLATION_OID,
        index::{
            operator_classes::{default_btree_operator_class, BTreeComparator},
            IndexKeyMetadata,
        },
    },
    expr::{
        compare_btree_inputs_with_catalog_and_control,
        compare_selected_values_with_catalog_and_collation, SQLValueCatalog,
    },
    ColumnType, SQLError,
};
use uqa_storage::{
    btree_index::retained::{ComparisonIndex, IndexPublication, KeyComparison, OrderedRows},
    read_control::StorageReadControl,
    StorageBackendError,
};

/// A default for the operator class's own type can be a non-default
/// interpretation of the actual key, for example integer ordered as OID.
pub(crate) fn comparison_order(order: &[IndexColumnOrder], types: &[ColumnType]) -> bool {
    order.iter().enumerate().any(|(position, key)| {
        // The physical key cannot represent a range subtype's comparator or
        // agtype's numeric and entity equality, even under their default class.
        let mut ty = types.get(position);
        while let Some(column) = ty {
            use uqa_sql::catalog::AGEBaseType;
            match column {
                ColumnType::DeclaredRange(_) | ColumnType::DeclaredMultirange(_) => return true,
                ColumnType::Domain { base, .. } => match AGEBaseType::from_column(column) {
                    Some(AGEBaseType::Value) => return true,
                    Some(AGEBaseType::GraphID) => break,
                    None => ty = Some(base),
                },
                ColumnType::Array(element) => ty = Some(element),
                _ => break,
            }
        }
        key.operator_class_oid.is_some_and(|id| {
            types
                .get(position)
                .and_then(default_btree_operator_class)
                .is_none_or(|class| class.oid != id)
        })
    })
}

struct Term {
    order: IndexColumnOrder,
    ty: Option<Produced<ColumnType>>,
    collation: u32,
    comparator: Option<BTreeComparator>,
}

pub(crate) struct IndexOrder {
    terms: Produced<Vec<Term>>,
}

fn storage(error: StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("ordered index", &error)
}

fn tuple(value: &Value) -> Result<&[Value], SQLError> {
    match value {
        Value::Row(row) => Ok(row.values()),
        _ => Err(SQLError::Internal("invalid ordered index tuple".into())),
    }
}

impl IndexOrder {
    pub(crate) fn select<'a>(
        order: &[IndexColumnOrder],
        metadata: impl Iterator<Item = IndexKeyMetadata<'a>>,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut terms = ProductionVec::new(*control);
        for (position, key) in metadata.enumerate() {
            control.check()?;
            let order = order.get(position).copied().unwrap_or_default();
            let comparator = order
                .operator_class_oid
                .map(|oid| BTreeComparator::select(oid, catalog, control))
                .transpose()?;
            let term = Term {
                order,
                ty: key
                    .ty
                    .map(|ty| ty.clone_with_control(control))
                    .transpose()?,
                collation: key.collation_oid.unwrap_or(DEFAULT_COLLATION_OID as u32),
                comparator,
            };
            terms.push_produced(control.finish(term, control.empty_reservation())?)?;
        }
        Ok(Self {
            terms: terms.finish()?,
        })
    }

    /// A declared comparator or a user-defined field may invoke SQL, even
    /// through a nested value. Its evaluation must never be replayed.
    pub(crate) fn uses_only_builtin_comparisons(&self) -> bool {
        self.terms.iter().all(|term| {
            matches!(term.comparator, None | Some(BTreeComparator::Builtin(_)))
                && term
                    .ty
                    .as_deref()
                    .is_some_and(|ty| !ty.is_catalog_dependent())
        })
    }

    pub(crate) fn compare_by<'a>(
        &self,
        name: &str,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
        mut values: impl FnMut(usize) -> (&'a Value, &'a Value),
    ) -> Result<Ordering, SQLError> {
        for (position, term) in self.terms.iter().enumerate() {
            control.check()?;
            let (left, right) = values(position);
            let order = if let Some(nulls) =
                crate::relational::null_order(left, right, term.order.nulls_first)
            {
                nulls
            } else {
                let ty = term.ty.as_deref();
                let result = match &term.comparator {
                    Some(BTreeComparator::Procedure(binding)) => catalog
                        .ok_or_else(|| SQLError::Internal("missing comparison catalog".into()))?
                        .invoke_btree_comparator(binding, (left, right), control)?,
                    Some(BTreeComparator::Missing { .. }) => {
                        return Err(SQLError::Internal(format!(
                            "missing support function {} for attribute {} of index \"{name}\"",
                            uqa_sql::catalog::index::operator_families::slots::COMPARISON,
                            position + 1,
                        )))
                    }
                    Some(BTreeComparator::Builtin(class)) => {
                        let ty =
                            ty.ok_or_else(|| SQLError::Internal("missing index key type".into()))?;
                        compare_btree_inputs_with_catalog_and_control(
                            class.bind_input(ty, class.name, control)?,
                            left,
                            right,
                            term.collation,
                            catalog,
                            control,
                        )?
                    }
                    None => compare_selected_values_with_catalog_and_collation(
                        left,
                        right,
                        ty,
                        term.collation,
                        control,
                        catalog,
                        None,
                    )?,
                };
                if term.order.descending {
                    result.reverse()
                } else {
                    result
                }
            };
            if !order.is_eq() {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    }
}

pub(crate) struct OrderedIndex<'a> {
    pub(crate) order: &'a IndexOrder,
    pub(crate) name: &'a str,
    pub(crate) catalog: Option<&'a dyn SQLValueCatalog>,
    pub(crate) control: &'a StorageReadControl,
}

impl OrderedIndex<'_> {
    fn answer(&self, request: &KeyComparison<'_>) -> Result<Ordering, SQLError> {
        let left = tuple(request.search)?;
        let right = tuple(request.stored)?;
        if left.len() != self.order.terms.len() || right.len() != left.len() {
            return Err(SQLError::Internal("wrong ordered index tuple width".into()));
        }
        self.order.compare_by(
            self.name,
            self.catalog,
            &self.control.production_control(),
            |index| (&left[index], &right[index]),
        )
    }

    /// This builder owns an unpublished root, so a stale path is an invariant violation.
    pub(crate) fn insert(
        &self,
        index: &mut ComparisonIndex,
        id: DocId,
        value: &Value,
    ) -> Result<(), SQLError> {
        self.replace(index, id, Some(value))
    }

    pub(crate) fn replace(
        &self,
        index: &mut ComparisonIndex,
        id: DocId,
        value: Option<&Value>,
    ) -> Result<(), SQLError> {
        let admitted = value.filter(|value| !matches!(value, Value::Null));
        let mut edit = index.edit(id, admitted, self.control).map_err(storage)?;
        while let Some(request) = edit.comparison() {
            let result = self.answer(&request)?;
            edit = edit.answer(result).map_err(storage)?;
        }
        match edit
            .finish()
            .map_err(storage)?
            .publish(index)
            .map_err(storage)?
        {
            IndexPublication::Applied => Ok(()),
            IndexPublication::Stale(_) => Err(SQLError::Internal(
                "private index root changed during build".into(),
            )),
        }
    }

    pub(crate) fn scan(
        &self,
        index: &ComparisonIndex,
        bounds: (Bound<&Value>, Bound<&Value>),
    ) -> Result<OrderedRows, SQLError> {
        let mut search = index
            .range(bounds.0, bounds.1, self.control)
            .map_err(storage)?;
        while let Some(request) = search.comparison() {
            let result = self.answer(&request)?;
            search = search.answer(result).map_err(storage)?;
        }
        search.finish().map_err(storage)
    }
}

/// Equality and fallible comparisons must use the same declaration during
/// a build, immediate validation, deferred rechecks and conflict arbitration.
pub(crate) struct IndexEquality<'a> {
    selected: Option<(&'a str, IndexOrder)>,
    collations: &'a uqa_sql::catalog::collations::KeyCollations,
    catalog: &'a dyn SQLValueCatalog,
    control: ProductionControl<'a>,
}

impl<'a> IndexEquality<'a> {
    pub(crate) fn for_key(
        key: &'a uqa_sql::catalog::index::EnforcedKey,
        catalog: &'a dyn SQLValueCatalog,
        control: ProductionControl<'a>,
    ) -> Result<Self, SQLError> {
        Self::new(
            key.index.as_ref().map(|relation| relation.name.as_str()),
            &key.key_types,
            &key.key_order,
            &key.equality_collations,
            catalog,
            control,
        )
    }
    pub(crate) fn tree<'r>(
        &'r self,
        control: &'r StorageReadControl,
    ) -> Result<OrderedIndex<'r>, SQLError> {
        let (name, order) = self
            .selected
            .as_ref()
            .ok_or_else(|| SQLError::Internal("no index order selected".into()))?;
        Ok(OrderedIndex {
            order,
            name,
            catalog: Some(self.catalog),
            control,
        })
    }

    pub(crate) fn new(
        name: Option<&'a str>,
        types: &[ColumnType],
        order: &[IndexColumnOrder],
        collations: &'a uqa_sql::catalog::collations::KeyCollations,
        catalog: &'a dyn SQLValueCatalog,
        control: ProductionControl<'a>,
    ) -> Result<Self, SQLError> {
        let selected = if comparison_order(order, types) {
            let name =
                name.ok_or_else(|| SQLError::Internal("missing comparison index identity".into()))?;
            let metadata = order.iter().enumerate().map(|(pos, key)| IndexKeyMetadata {
                ty: types.get(pos),
                array_dimensions: 0,
                collation_oid: key.collation_oid.or_else(|| collations.get(pos)),
            });
            Some((
                name,
                IndexOrder::select(order, metadata, Some(catalog), &control)?,
            ))
        } else {
            None
        };
        Ok(Self {
            selected,
            collations,
            catalog,
            control,
        })
    }

    pub(crate) fn matching(
        &self,
        reader: &dyn crate::mutation::constraints::context::MutationIndexRead,
        table: &str,
        index: &uqa_sql::catalog::index::IndexCatalogIdentity,
        values: &[Value],
        ignored: Option<DocId>,
    ) -> Result<Option<DocId>, SQLError> {
        use Bound::Included;
        let input = reader.comparison_input(table, index)?;
        let driver = self.tree(&input.control)?;
        let tree = input.visible(&driver, &index.physical_key, ignored)?;
        let tuple = Value::Row(values.to_vec().into());
        let mut matches = driver.scan(&tree, (Included(&tuple), Included(&tuple)))?;
        matches.next().transpose().map_err(storage)
    }

    pub(crate) fn equal(&self, left: &[Value], right: &[Value]) -> Result<bool, SQLError> {
        if let Some((name, order)) = &self.selected {
            if left.len() != order.terms.len() || left.len() != right.len() {
                return Err(SQLError::Internal("invalid index key arity".into()));
            }
            return Ok(order
                .compare_by(name, Some(self.catalog), &self.control, |i| {
                    (&left[i], &right[i])
                })?
                .is_eq());
        }
        crate::mutation::constraints::index_keys::key_values_equal_with_collations(
            left,
            right,
            self.collations,
            self.catalog,
            &self.control,
        )
    }
}
