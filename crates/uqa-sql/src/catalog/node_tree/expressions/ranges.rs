//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range-table addresses and column permissions for a stored SELECT.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::select::native_discriminant;
use super::schema::{ColumnReference, ExpressionSchema, VariableReference};
use super::{ColumnType, Field, Node, SQLError};
use crate::ast::{CompositeTypeReference, FromClause, InternalColumnRef};
use crate::catalog::security::rights::Privilege;
use crate::expr::composites::{physical_row_fields, CompositeTypeDescriptor};
use crate::plan::SourcePlan;
use crate::schema::ScalarTypeSchema;
use crate::RowSchema;
use uqa_core::memory::ProductionControl;

pub struct StoredRangeRelation {
    pub row_type: CompositeTypeReference,
    pub descriptor: Arc<CompositeTypeDescriptor>,
    pub kind: crate::catalog::resolution::RelationKind,
    pub partitioned: bool,
}

pub trait ExpressionRelations {
    fn range_relation(&self, reference: &str) -> Result<StoredRangeRelation, SQLError>;
}

struct Range {
    name: String,
    row_type: ColumnType,
    oid: u32,
    entry: Node,
    inherited: bool,
    selected: RefCell<BTreeSet<i64>>,
}

pub(super) struct RangeScope<'a> {
    parent: &'a dyn ExpressionSchema,
    local: RowSchema,
    addresses: Vec<(usize, i64)>,
    ranges: Vec<Range>,
    pub(super) has_aggregates: Cell<bool>,
}

pub(super) trait RangeSource {
    fn tables(
        &self,
        scope: &mut RangeScope<'_>,
        catalog: &dyn ExpressionRelations,
    ) -> Result<(), SQLError>;
}

// The syntax tree and its lowered type-inference plan preserve the same relation fields.
macro_rules! range_source {
    ($source:ty) => {
        impl RangeSource for $source {
            fn tables(
                &self,
                scope: &mut RangeScope<'_>,
                catalog: &dyn ExpressionRelations,
            ) -> Result<(), SQLError> {
                match self {
                    Self::Table {
                        name,
                        qualifier,
                        alias,
                        column_aliases,
                        bound_columns,
                        include_descendants,
                        ..
                    } => scope.table(
                        catalog.range_relation(name)?,
                        alias.as_deref().unwrap_or(qualifier),
                        alias.is_some(),
                        column_aliases,
                        bound_columns.as_deref(),
                        *include_descendants,
                    ),
                    Self::Join {
                        left,
                        right,
                        comma: true,
                        ..
                    } => {
                        left.tables(scope, catalog)?;
                        right.tables(scope, catalog)
                    }
                    _ => Err(SQLError::Unsupported("catalog subquery FROM item".into())),
                }
            }
        }
    };
}
range_source!(FromClause);
range_source!(SourcePlan);

impl<'a> RangeScope<'a> {
    pub(super) fn new<T: RangeSource>(
        parent: &'a dyn ExpressionSchema,
        source: Option<&T>,
        catalog: Option<&dyn ExpressionRelations>,
    ) -> Result<Self, SQLError> {
        let mut frame = Self {
            parent,
            local: RowSchema::default(),
            addresses: Vec::new(),
            ranges: Vec::new(),
            has_aggregates: Cell::new(false),
        };
        if let Some(source) = source {
            source.tables(
                &mut frame,
                catalog.ok_or_else(|| {
                    SQLError::Unsupported("catalog relation descriptors are unavailable".into())
                })?,
            )?;
        }
        Ok(frame)
    }

    fn table(
        &mut self,
        relation: StoredRangeRelation,
        name: &str,
        explicit_alias: bool,
        aliases: &[String],
        bound: Option<&[String]>,
        inherited: bool,
    ) -> Result<(), SQLError> {
        let descriptor = &relation.descriptor;
        if descriptor.relation_oid != relation.row_type.relation_oid
            || descriptor.type_oid != relation.row_type.oid
        {
            return Err(super::super::invalid(
                "range descriptor has a different relation identity",
            ));
        }
        let control = ProductionControl::uncontrolled();
        let base = RowSchema::with_column_metadata(
            Some(name),
            descriptor
                .attributes
                .iter()
                .map(|a| (a.name.clone(), Some(a.ty.clone()), a.collation_oid)),
        );
        let selected = crate::semantics::bound_source_schema(&base, bound)?;
        let renamed = crate::binding::alias_table_schema(&selected, name, aliases, &control)?;
        let row_type = ColumnType::Composite(relation.row_type);
        let index = self.ranges.len();
        let mut numbers = Vec::with_capacity(selected.len());
        for physical in selected.columns() {
            let (_, attr) = descriptor
                .attribute(physical)
                .ok_or_else(|| SQLError::UnknownColumn(physical.clone()))?;
            numbers.push(attr.number);
            self.addresses.push((index, i64::from(attr.number)));
        }

        let (alias, exposed) =
            physical_aliases(descriptor, name, explicit_alias, aliases, &numbers)?;
        let mut local = renamed;
        if relation.kind.has_system_columns() {
            let mut metadata = Vec::new();
            for &(number, name, kind) in &crate::schema::columns::SYSTEM_ATTRIBUTES {
                if let Some(ty) = crate::catalog::type_metadata::builtin_scalar_type(kind as u32) {
                    metadata.push((name.to_owned(), Some(ty.clone()), None));
                    self.addresses.push((index, i64::from(number)));
                }
            }
            let system = RowSchema::with_column_metadata(Some(name), metadata);
            local = RowSchema::join(&local, &system, []);
        }
        local = local.with_relation_row_type(name, row_type.clone())?;
        self.local = if self.ranges.is_empty() {
            local
        } else {
            RowSchema::join(&self.local, &local, [])
        };
        let oid = descriptor.relation_oid;
        let ordinal =
            i64::try_from(index + 1).map_err(|_| super::super::invalid("range index overflow"))?;
        let entry = Node::new(
            "RANGETBLENTRY",
            [
                ("alias", alias),
                ("eref", exposed),
                (
                    "rtekind",
                    native_discriminant(pg_query::protobuf::RteKind::RteRelation),
                ),
                ("relid", i64::from(oid).into()),
                ("inh", inherited.into()),
                (
                    "relkind",
                    Field::Atom(relation.kind.catalog_code(relation.partitioned).into()),
                ),
                (
                    "rellockmode",
                    i64::from(pg_query::LockMode::AccessShareLock as i32).into(),
                ),
                ("perminfoindex", ordinal.into()),
                ("tablesample", Field::Null),
                ("lateral", false.into()),
                ("inFromCl", true.into()),
                ("securityQuals", Field::Null),
            ],
        );
        self.ranges.push(Range {
            name: name.to_owned(),
            oid,
            row_type,
            inherited,
            entry,
            selected: RefCell::default(),
        });
        Ok(())
    }

    pub(super) fn into_nodes(self) -> (Field, Field, Field) {
        let mut entries = Vec::new();
        let mut permissions = Vec::new();
        let mut from = Vec::new();
        for (position, range) in self.ranges.into_iter().enumerate() {
            entries.push(range.entry.into());
            let selected = range
                .selected
                .into_inner()
                .into_iter()
                .map(crate::schema::columns::permission_bit);
            permissions.push(
                Node::new(
                    "RTEPERMISSIONINFO",
                    [
                        ("relid", i64::from(range.oid).into()),
                        ("inh", range.inherited.into()),
                        ("requiredPerms", (Privilege::Select as i64).into()),
                        ("checkAsUser", 0.into()),
                        ("selectedCols", bitmap(selected)),
                        ("insertedCols", bitmap([])),
                        ("updatedCols", bitmap([])),
                    ],
                )
                .into(),
            );
            let ordinal = i64::try_from(position + 1).expect("validated range index");
            from.push(Node::new("RANGETBLREF", [("rtindex", ordinal.into())]).into());
        }
        (
            super::rows::node_list(entries),
            super::rows::node_list(permissions),
            super::rows::node_list(from),
        )
    }

    fn column_scope(&self, name: &str) -> &dyn ScalarTypeSchema {
        if self.local.has_unqualified_column(name) {
            &self.local
        } else {
            self.parent
        }
    }
    fn relation_scope(&self, name: &str) -> &dyn ScalarTypeSchema {
        if self.local.has_qualifier(name) {
            &self.local
        } else {
            self.parent
        }
    }
}

pub(super) fn bitmap(bits: impl IntoIterator<Item = i64>) -> Field {
    Field::List(
        std::iter::once(Field::Atom("b".into()))
            .chain(bits.into_iter().map(Field::from))
            .collect(),
    )
}

fn physical_aliases(
    descriptor: &CompositeTypeDescriptor,
    name: &str,
    explicit: bool,
    aliases: &[String],
    numbers: &[i16],
) -> Result<(Field, Field), SQLError> {
    let mut exposed: Vec<String> = physical_row_fields(
        descriptor.physical_width(),
        descriptor
            .attributes
            .iter()
            .map(|column| (column.number, column.name.clone())),
    )
    .map(Option::unwrap_or_default)
    .collect();
    let mut supplied = Vec::new();
    for (alias, number) in aliases.iter().zip(numbers) {
        let position = usize::try_from(*number - 1)
            .map_err(|_| super::super::invalid("invalid physical attribute"))?;
        supplied.resize(position + 1, String::new());
        supplied[position].clone_from(alias);
        exposed[position].clone_from(alias);
    }
    let alias = if explicit {
        alias_node(name, supplied)
    } else {
        Field::Null
    };
    Ok((alias, alias_node(name, exposed)))
}

fn alias_node(name: &str, columns: Vec<String>) -> Field {
    Node::new(
        "ALIAS",
        [
            ("aliasname", Field::String(name.into())),
            (
                "colnames",
                super::rows::node_list(columns.into_iter().map(Field::StringValue).collect()),
            ),
        ],
    )
    .into()
}

impl ScalarTypeSchema for RangeScope<'_> {
    fn has_unqualified_column(&self, name: &str) -> bool {
        self.column_scope(name).has_unqualified_column(name)
    }
    fn column_is_ambiguous(&self, name: &str) -> bool {
        self.column_scope(name).column_is_ambiguous(name)
    }
    fn type_of(&self, name: &str) -> Option<&ColumnType> {
        self.column_scope(name).type_of(name)
    }
    fn collation_of(&self, name: &str) -> Option<u32> {
        self.column_scope(name).collation_of(name)
    }
    fn column_type(&self, position: usize) -> Option<&ColumnType> {
        self.local.column_type(position)
    }
    fn column_collation(&self, position: usize) -> Option<u32> {
        self.local.column_collation(position)
    }
    fn internal_type(&self, key: InternalColumnRef) -> Option<&ColumnType> {
        self.local.internal_type(key)
    }
    fn has_qualifier(&self, name: &str) -> bool {
        self.relation_scope(name).has_qualifier(name)
    }
    fn whole_row_type(&self, name: &str) -> Option<&ColumnType> {
        self.relation_scope(name).whole_row_type(name)
    }
    fn has_qualified_column(&self, q: &str, n: &str) -> bool {
        self.relation_scope(q).has_qualified_column(q, n)
    }
    fn qualified_column_is_ambiguous(&self, q: &str, n: &str) -> bool {
        self.relation_scope(q).qualified_column_is_ambiguous(q, n)
    }
    fn qualified_type(&self, q: &str, n: &str) -> Option<&ColumnType> {
        self.relation_scope(q).qualified_type(q, n)
    }
    fn qualified_collation(&self, q: &str, n: &str) -> Option<u32> {
        self.relation_scope(q).qualified_collation(q, n)
    }
    fn columns_are_open(&self, q: Option<&str>) -> bool {
        q.map_or_else(
            || self.parent.columns_are_open(None),
            |q| self.relation_scope(q).columns_are_open(Some(q)),
        )
    }
    fn physical_schema(&self) -> Option<&RowSchema> {
        None
    }
}

impl ExpressionSchema for RangeScope<'_> {
    fn query_depth(&self) -> usize {
        self.parent.query_depth() + 1
    }

    fn record_aggregate(&self, owner: usize) {
        if owner == self.query_depth() {
            self.has_aggregates.set(true);
        } else {
            self.parent.record_aggregate(owner);
        }
    }

    fn variable_relation_oid(&self, range: i64, attribute: i64, levels: i64) -> Option<u32> {
        if levels > 0 {
            return self
                .parent
                .variable_relation_oid(range, attribute, levels - 1);
        }
        let position = usize::try_from(range).ok()?.checked_sub(1)?;
        self.ranges.get(position).map(|range| range.oid)
    }

    fn column_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<ColumnReference<'_>, SQLError> {
        Ok(self.variable_reference(name, qualifier, false)?.column)
    }

    fn variable_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
        whole_row: bool,
    ) -> Result<VariableReference<'_>, SQLError> {
        let whole = whole_row
            || (qualifier.is_none()
                && !self.has_unqualified_column(name)
                && self.has_qualifier(name));
        let local = if whole {
            self.local.has_qualifier(name)
        } else {
            qualifier.map_or_else(
                || self.local.has_unqualified_column(name),
                |q| self.local.has_qualifier(q),
            )
        };
        if !local {
            let mut outer = self.parent.variable_reference(name, qualifier, whole)?;
            outer.levels_up += 1;
            return Ok(outer);
        }
        let (index, column) = if whole {
            let index = self
                .ranges
                .iter()
                .position(|range| range.name == name)
                .ok_or_else(|| SQLError::UnknownTable(name.into()))?;
            (
                index,
                ColumnReference {
                    attribute_number: 0,
                    ty: &self.ranges[index].row_type,
                    collation_oid: 0,
                },
            )
        } else {
            let ambiguous = qualifier.map_or_else(
                || self.local.column_is_ambiguous(name),
                |q| self.local.qualified_column_is_ambiguous(q, name),
            );
            if ambiguous {
                return Err(SQLError::AmbiguousColumn(name.into()));
            }
            let position = qualifier
                .map_or_else(
                    || self.local.unqualified_position(name),
                    |q| self.local.qualified_position(q, name),
                )
                .ok_or_else(|| SQLError::UnknownColumn(name.into()))?;
            let (index, number) = self.addresses[position];
            let mut column = self.local.column_reference(name, qualifier)?;
            column.attribute_number = number;
            (index, column)
        };
        self.ranges[index]
            .selected
            .borrow_mut()
            .insert(column.attribute_number);
        Ok(VariableReference {
            column,
            range: i64::try_from(index + 1).expect("validated range index"),
            levels_up: 0,
        })
    }
}
