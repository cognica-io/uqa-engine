//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare opaque physical index bindings once per retained registry and evaluate their keys in execution.

use crate::mutation::constraints::index_keys::{
    index_key_values, index_predicate_accepts, IndexExpressionContext,
};
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uqa_core::memory::RetainedValue;
use uqa_core::Value;
use uqa_sql::{
    ast::{ColumnDef, IndexKey, TableKeyConstraint},
    catalog::{
        access_methods::{stored_index_method, AccessMethodOID, BTREE, HASH},
        collations::KeyCollations,
    },
    SQLError,
};
use uqa_storage::{
    document_store::Document, StorageBackendError, StorageBackendResult, ValueIndexKey,
};

type IndexRows = crate::catalog::index::registry::CatalogIndexes;

pub fn column_value<'a>(document: &'a Document, column: &str) -> &'a Value {
    document.get(column).unwrap_or(&Value::Null)
}

/// A simple unique key uses the column's posting list. The same layout
/// governs publication, the command overlay and conflict rechecks.
pub(crate) fn key_requires_tuple(
    keys: &[IndexKey],
    unique: bool,
    collations: &KeyCollations,
) -> bool {
    keys.iter().any(|key| key.column().is_none())
        || (unique && (keys.len() > 1 || !collations.is_empty()))
}

struct PreparedIndex {
    name: String,
    table: String,
    method: Option<AccessMethodOID>,
    btree_fill: Option<uqa_sql::schema::indexes::options::BTreeFillFactor>,
    keys: Vec<IndexKey>,
    definition: super::IndexDefinition,
}

/// One catalog index, even when another index uses the same physical column accelerator.
#[derive(Clone, Copy)]
pub(crate) struct LocalIndex<'a> {
    key: &'a String,
    index: &'a PreparedIndex,
}

impl<'a> LocalIndex<'a> {
    fn search_fields(self, columns: &[ColumnDef]) -> impl Iterator<Item = ValueIndexKey> + 'a {
        self.search_keys(columns).map(|(_, field)| field)
    }

    /// A tuple accelerator represents the entire key. Each column keeps
    /// its declared ordinal, including after an expression key.
    fn search_keys(
        self,
        columns: &[ColumnDef],
    ) -> impl Iterator<Item = (usize, ValueIndexKey)> + 'a {
        let btree = self.index.method == Some(BTREE.oid);
        let tuple = self.index.method == Some(HASH.oid)
            || (btree && self.index.stores_tuple(&self.index.collations(columns)));
        let stores_columns = !self.index.uses_comparator()
            && (btree
                || self
                    .index
                    .definition
                    .relationships
                    .owning_constraint
                    .is_some());
        tuple
            .then(|| (0, ValueIndexKey::Index(self.key.clone())))
            .into_iter()
            .chain(
                self.index
                    .keys
                    .iter()
                    .enumerate()
                    .filter(move |_| stores_columns)
                    .filter_map(|(ordinal, key)| {
                        key.column()
                            .map(|name| (ordinal, ValueIndexKey::Column(name.to_owned())))
                    }),
            )
    }

    fn included_fields(self) -> impl Iterator<Item = ValueIndexKey> + 'a {
        self.index
            .definition
            .included_columns
            .iter()
            .filter(move |_| self.index.method == Some(BTREE.oid))
            .cloned()
            .map(ValueIndexKey::Column)
    }

    pub(crate) fn value_fields(
        self,
        columns: &[ColumnDef],
    ) -> impl Iterator<Item = ValueIndexKey> + 'a {
        self.search_fields(columns).chain(self.included_fields())
    }
}

impl PreparedIndex {
    fn scan_owner(
        &self,
        table_id: [u8; 16],
    ) -> Option<uqa_core::catalog_identity::CatalogObjectIdentity> {
        let catalog = self.definition.catalog.as_ref()?;
        (self.definition.state.valid()
            && self.definition.predicate.is_none()
            && catalog.table_object_id == table_id)
            .then_some(catalog.identity)
    }

    fn for_analysis(&self) -> crate::maintenance::analyze::indexes::AnalyzeIndex<'_> {
        crate::maintenance::analyze::indexes::AnalyzeIndex {
            table: &self.table,
            btree_fill: self.btree_fill,
            keys: &self.keys,
            definition: &self.definition,
        }
    }

    fn collations(&self, columns: &[ColumnDef]) -> KeyCollations {
        KeyCollations::from_declaration(
            &self.keys,
            &self.definition.key_types,
            &self.definition.column_order,
            columns,
        )
    }

    fn bound_collations(
        &self,
        context: IndexExpressionContext<'_>,
        columns: &mut Option<
            uqa_sql::catalog::table_definition::SharedTableDefinition<Vec<ColumnDef>>,
        >,
    ) -> Result<KeyCollations, SQLError> {
        let needs_columns = self.keys.iter().enumerate().any(|(position, key)| {
            key.column().is_some()
                && self
                    .definition
                    .column_order
                    .get(position)
                    .and_then(|order| order.collation_oid)
                    .is_none()
                && self
                    .definition
                    .key_types
                    .get(position)
                    .is_none_or(uqa_sql::schema::composites::type_is_collatable)
        });
        if !needs_columns {
            return Ok(self.collations(&[]));
        }
        let columns = match columns {
            Some(columns) => columns,
            None => columns.insert(
                context
                    .catalog
                    .index_key_columns(&self.table, &context.control)?
                    .ok_or_else(|| SQLError::UnknownTable(self.table.clone()))?,
            ),
        };
        Ok(self.collations(columns))
    }

    fn uses_comparator(&self) -> bool {
        self.method == Some(BTREE.oid)
            && super::ordered::comparison_order(
                &self.definition.column_order,
                &self.definition.key_types,
            )
    }

    fn stores_tuple(&self, collations: &KeyCollations) -> bool {
        self.method == Some(HASH.oid)
            || self.uses_comparator()
            || self.definition.predicate.is_some()
            || key_requires_tuple(&self.keys, self.definition.unique, collations)
    }
}

#[derive(Default)]
pub struct PhysicalIndexDefinitions {
    indexes: BTreeMap<(String, String), PreparedIndex>,
}

struct CacheEntry {
    source: RetainedValue<IndexRows>,
    prepared: Arc<PhysicalIndexDefinitions>,
}

/// Clones share one immutable derivation selected by Arc identity. Copy-on-write publication, refresh and rollback select their exact registry without sharing physical handles or session state.
#[derive(Clone, Default)]
pub struct PhysicalIndexCache {
    entry: Arc<Mutex<Option<CacheEntry>>>,
}

impl PhysicalIndexCache {
    pub fn bind(
        &self,
        source: RetainedValue<IndexRows>,
    ) -> StorageBackendResult<Arc<PhysicalIndexDefinitions>> {
        let mut retained = self.entry.lock();
        if let Some(entry) = retained
            .as_ref()
            .filter(|entry| RetainedValue::ptr_eq(&entry.source, &source))
        {
            return Ok(entry.prepared.clone());
        }
        let prepared = Arc::new(PhysicalIndexDefinitions::prepare(&source)?);
        *retained = Some(CacheEntry {
            source,
            prepared: prepared.clone(),
        });
        Ok(prepared)
    }
}

impl PhysicalIndexDefinitions {
    /// Expression keys and predicates may invoke runtime callbacks during row publication. Their retained registry must be checked before deferring another index's visible changes.
    pub fn row_publication_uses_expressions(&self, table: &str) -> bool {
        self.local_indexes(table).any(|binding| {
            binding.index.method == Some(HASH.oid)
                || binding.index.uses_comparator()
                || binding.index.keys.iter().any(|key| key.column().is_none())
                || binding.index.definition.predicate.is_some()
        })
    }

    fn prepare(rows: &IndexRows) -> StorageBackendResult<Self> {
        let mut indexes = BTreeMap::new();
        for row in rows.values() {
            let definition = super::index_definition(row)?;
            let identity = definition.catalog.as_ref().ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "index `{}` has no physical identity",
                    row.relation.qualified_name()
                ))
            })?;
            identity
                .validate(identity.table_object_id)
                .map_err(|error| StorageBackendError::Other(error.to_string()))?;
            let method = stored_index_method(&row.index_type).map(|method| method.oid);
            let btree_fill = (method == Some(BTREE.oid))
                .then(|| {
                    uqa_sql::schema::indexes::options::BTreeFillFactor::from_parameters(
                        &row.parameters_json,
                    )
                })
                .transpose()
                .map_err(|error| StorageBackendError::backend("physical index options", error))?;
            if indexes
                .insert(
                    (row.table_name.clone(), identity.physical_key.clone()),
                    PreparedIndex {
                        name: row.relation.name.clone(),
                        table: row.table_name.clone(),
                        method,
                        btree_fill,
                        keys: IndexKey::read_stored_uncontrolled(&row.columns_json).map_err(
                            |error| StorageBackendError::backend("physical index keys", error),
                        )?,
                        definition,
                    },
                )
                .is_some()
            {
                return Err(StorageBackendError::Other(
                    "duplicate physical index namespace".into(),
                ));
            }
        }
        Ok(Self { indexes })
    }

    pub(crate) fn comparison_indexes<'a>(
        &'a self,
        table: &'a str,
    ) -> impl Iterator<Item = &'a uqa_sql::catalog::index::IndexCatalogIdentity> {
        self.local_indexes(table)
            .filter(|binding| binding.index.uses_comparator())
            .filter_map(|binding| binding.index.definition.catalog.as_ref())
    }

    /// Every field with an accelerator: the search keys and the columns that indexes only carry.
    pub fn indexable_fields(
        &self,
        table: &str,
        columns: &[ColumnDef],
        constraints: &[TableKeyConstraint],
    ) -> StorageBackendResult<Vec<ValueIndexKey>> {
        let mut fields = self.search_fields(table, columns, constraints);
        fields.extend(self.included_columns(table));
        Ok(fields.into_iter().collect())
    }

    /// Searchable field accelerators, complete SQL tuples and hash buckets.
    /// Each hash index owns its buckets independently of column accelerators.
    pub fn search_fields(
        &self,
        table: &str,
        columns: &[ColumnDef],
        constraints: &[TableKeyConstraint],
    ) -> BTreeSet<ValueIndexKey> {
        let mut fields = BTreeSet::new();
        for column in columns
            .iter()
            .filter(|column| column.primary_key || column.unique)
        {
            fields.insert(ValueIndexKey::Column(column.name.clone()));
        }
        for constraint in constraints {
            fields.extend(
                constraint
                    .columns
                    .iter()
                    .cloned()
                    .map(ValueIndexKey::Column),
            );
        }
        for (key, index) in self
            .value_indexes(table)
            .filter(|(_, index)| !index.uses_comparator())
        {
            fields.extend(LocalIndex { key, index }.search_fields(columns));
        }
        fields
    }

    /// Select one catalog owner for a shared search accelerator. A partial index cannot
    /// supply an unrestricted field predicate. Prefer a leading key, then a shorter
    /// key and a stable catalog order when more than one declaration can supply it.
    pub fn field_scan_owner(
        &self,
        table: &str,
        table_id: [u8; 16],
        columns: &[ColumnDef],
        field: &ValueIndexKey,
    ) -> Option<uqa_core::catalog_identity::CatalogObjectIdentity> {
        self.field_binding(table, table_id, columns, field)
            .map(|(owner, _)| owner)
    }

    /// Retain the selected declaration for the planner's physical size estimate.
    pub fn field_scan_index<'a>(
        &'a self,
        table: &'a str,
        table_id: [u8; 16],
        columns: &[ColumnDef],
        field: &ValueIndexKey,
    ) -> Option<crate::maintenance::analyze::indexes::AnalyzeIndex<'a>> {
        self.field_binding(table, table_id, columns, field)
            .map(|(_, binding)| binding.index.for_analysis())
    }

    /// The selected physical index supplies both its statistics owner and its local name.
    fn field_binding<'a>(
        &'a self,
        table: &'a str,
        table_id: [u8; 16],
        columns: &[ColumnDef],
        field: &ValueIndexKey,
    ) -> Option<(
        uqa_core::catalog_identity::CatalogObjectIdentity,
        LocalIndex<'a>,
    )> {
        self.local_indexes(table)
            .filter_map(|binding| {
                let index = binding.index;
                let owner = index.scan_owner(table_id)?;
                let (position, _) = binding.search_keys(columns).find(|(_, key)| key == field)?;
                Some(((position, index.keys.len(), owner.oid), (owner, binding)))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, identity)| identity)
    }

    /// Report the keys and INCLUDE columns of the selected index alone.
    /// Other live column accelerators may still serve the row projection.
    pub fn scan_projection(
        &self,
        table: &str,
        definition: &crate::catalog::CatalogTableSnapshot,
        key: crate::query::table_read::ScanIndex<'_>,
        fields: &[String],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::query::table_read::IndexProjection>, SQLError> {
        use crate::query::table_read::{IndexProjection, ScanIndex};
        let columns = &definition.columns;
        control.check()?;
        let selected = match key {
            ScanIndex::Owner(owner) => self
                .local_indexes(table)
                .find(|binding| binding.index.scan_owner(definition.object_id) == Some(owner)),
            ScanIndex::Catalog(name) => self.local_indexes(table).find(|binding| {
                binding.index.name == name
                    && binding.index.scan_owner(definition.object_id).is_some()
            }),
            ScanIndex::Field(field) => self
                .field_binding(
                    table,
                    definition.object_id,
                    columns,
                    &ValueIndexKey::Column(field.into()),
                )
                .map(|(_, binding)| binding),
        };
        let Some(selected) = selected else {
            return Ok(None);
        };
        let mut stored = uqa_core::memory::ProductionVec::new(*control);
        for key in selected.value_fields(columns) {
            control.check()?;
            if let ValueIndexKey::Column(name) = key {
                stored.push_produced(control.copy_text(&name)?)?;
            }
        }
        let columns = stored.finish()?;
        let mut covers = true;
        for field in fields {
            control.check()?;
            if !columns.contains(field) {
                covers = false;
                break;
            }
        }
        Ok(Some(IndexProjection {
            name: control.copy_text(&selected.index.name)?,
            covers,
            columns,
        }))
    }

    /// The physical vector binding selects a single declared index per field.
    pub fn diskann_owner(
        &self,
        table: &str,
        table_id: [u8; 16],
        field: &str,
    ) -> Option<uqa_core::catalog_identity::CatalogObjectIdentity> {
        self.local_indexes(table).find_map(|binding| {
            let index = binding.index;
            if index.method != Some(uqa_sql::catalog::access_methods::DISKANN.oid)
                || !matches!(&index.keys[..], [key] if key.column() == Some(field))
            {
                return None;
            }
            index.scan_owner(table_id)
        })
    }

    /// Store included columns and comparator inputs without a Core-ordered
    /// lookup. Only the selected comparator may order a declared tuple.
    pub fn carried_fields(
        &self,
        table: &str,
        columns: &[ColumnDef],
        constraints: &[TableKeyConstraint],
    ) -> BTreeSet<ValueIndexKey> {
        let search = self.search_fields(table, columns, constraints);
        self.included_columns(table)
            .filter(|field| !search.contains(field))
            .collect()
    }

    /// Ordinary physical index declarations on the local heap, including predicate-only indexes.
    pub fn analyze_indexes<'a>(
        &'a self,
        table: &'a str,
    ) -> impl Iterator<Item = crate::maintenance::analyze::indexes::AnalyzeIndex<'a>> {
        self.built_indexes(table, None)
    }

    /// Rebuild each catalog index in relation OID order. Multiple indexes may share a physical accelerator.
    pub fn rebuild_relation(
        &self,
        table: &str,
        columns: &[ColumnDef],
        fields: Vec<ValueIndexKey>,
        mut rebuild: impl FnMut(&[ValueIndexKey]) -> StorageBackendResult<()>,
        rebuilt: &mut dyn FnMut() -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        let mut remaining: BTreeSet<_> = fields.into_iter().collect();
        let mut relations: Vec<_> = self.local_indexes(table).collect();
        relations.sort_unstable_by_key(|binding| {
            binding
                .index
                .definition
                .catalog
                .as_ref()
                .expect("prepared index has a catalog identity")
                .identity
                .oid
        });
        for relation in relations {
            let fields: Vec<_> = relation
                .value_fields(columns)
                .filter(|field| remaining.remove(field))
                .collect();
            rebuild(&fields)?;
            rebuilt()?;
        }
        // A constraint can also require a column accelerator without a separate index relation.
        if !remaining.is_empty() {
            rebuild(&remaining.into_iter().collect::<Vec<_>>())?;
        }
        Ok(())
    }

    pub(crate) fn local_indexes<'a>(
        &'a self,
        table: &'a str,
    ) -> impl Iterator<Item = LocalIndex<'a>> + Clone {
        self.declarations(table)
            .filter(|binding| binding.index.definition.state.ready())
    }

    fn declarations<'a>(&'a self, table: &'a str) -> impl Iterator<Item = LocalIndex<'a>> + Clone {
        self.indexes
            .range((table.to_owned(), String::new())..)
            .take_while(move |((owner, _), _)| owner == table)
            .map(|((_, key), index)| LocalIndex { key, index })
    }

    /// A build measures its own new storage before other statements can maintain or scan the index.
    pub fn built_indexes<'a>(
        &'a self,
        table: &'a str,
        built: Option<[u8; 16]>,
    ) -> impl Iterator<Item = crate::maintenance::analyze::indexes::AnalyzeIndex<'a>> {
        self.declarations(table)
            .filter(move |binding| match built {
                Some(id) => binding
                    .index
                    .definition
                    .catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.identity.object_id == id),
                None => binding.index.definition.state.ready(),
            })
            .map(|binding| binding.index.for_analysis())
    }

    fn selected_index(
        &self,
        table: &str,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
    ) -> Option<LocalIndex<'_>> {
        let ((_, key), index) = self
            .indexes
            .get_key_value(&(table.to_owned(), binding.physical_key.clone()))?;
        (index.definition.catalog.as_ref()?.identity.object_id == binding.identity.object_id)
            .then_some(LocalIndex { key, index })
    }

    pub fn analyze_index(
        &self,
        table: &str,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
    ) -> Option<crate::maintenance::analyze::indexes::AnalyzeIndex<'_>> {
        self.selected_index(table, binding)
            .map(|index| index.index.for_analysis())
    }

    /// Accelerators storing the selected index, including any column accelerators shared with siblings.
    pub fn fields_for_index(
        &self,
        table: &str,
        identity: &uqa_sql::catalog::index::IndexCatalogIdentity,
        columns: &[ColumnDef],
    ) -> StorageBackendResult<Vec<ValueIndexKey>> {
        let binding = self.selected_index(table, identity).ok_or_else(|| {
            StorageBackendError::Other("selected index has no physical definition".into())
        })?;
        Ok(binding
            .value_fields(columns)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    /// The physical key that represents this index's entries. Included columns and accelerators for sibling indexes have independent populations.
    pub fn build_key(
        &self,
        table: &str,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
        columns: &[ColumnDef],
    ) -> Option<ValueIndexKey> {
        let selected = self.selected_index(table, binding)?;
        if !matches!(selected.index.method,Some(m) if m==BTREE.oid || m==HASH.oid) {
            return None;
        }
        selected.search_fields(columns).next()
    }

    fn value_indexes<'a>(
        &'a self,
        table: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a PreparedIndex)> + 'a {
        self.local_indexes(table)
            .filter(|binding| matches!(binding.index.method,Some(m) if m==BTREE.oid || m==HASH.oid))
            .map(|binding| (binding.key, binding.index))
    }

    fn included_columns<'a>(&'a self, table: &'a str) -> impl Iterator<Item = ValueIndexKey> + 'a {
        self.local_indexes(table)
            .flat_map(LocalIndex::included_fields)
            .chain(
                self.value_indexes(table)
                    .filter(|(_, index)| index.uses_comparator())
                    .map(|(key, _)| ValueIndexKey::Index(key.clone())),
            )
    }

    pub fn document_values(
        &self,
        expressions: IndexExpressionContext<'_>,
        table: &str,
        fields: &[ValueIndexKey],
        document: &Document,
    ) -> Result<BTreeMap<ValueIndexKey, Value>, SQLError> {
        self.document_values_with_prepared_keys(expressions, table, fields, document, None)
    }

    /// Physical writes can reuse keys evaluated for this tuple and index incarnation before its view checks.
    pub fn document_values_with_prepared_keys(
        &self,
        expressions: IndexExpressionContext<'_>,
        table: &str,
        fields: &[ValueIndexKey],
        document: &Document,
        prepared: Option<&Document>,
    ) -> Result<BTreeMap<ValueIndexKey, Value>, SQLError> {
        let mut columns = None;
        fields
            .iter()
            .map(|field| {
                let value = match field {
                    ValueIndexKey::Column(column) => column_value(document, column).clone(),
                    ValueIndexKey::Index(key) => {
                        let index = self
                            .indexes
                            .get(&(table.to_owned(), key.clone()))
                            .ok_or_else(|| {
                                SQLError::Internal(format!(
                                    "missing physical index definition {key}"
                                ))
                            })?;
                        let collations = index.bound_collations(expressions, &mut columns)?;
                        expression_value(
                            index,
                            expressions,
                            &collations,
                            table,
                            document,
                            prepared.and_then(|values| values.get(key)),
                        )?
                    }
                };
                Ok((field.clone(), value))
            })
            .collect()
    }

    /// Form hash buckets, B-tree expression keys, partial-index entries and composite unique keys. A rejected predicate produces a NULL marker distinct from every row-valued key.
    pub fn command_expression_values(
        &self,
        expressions: IndexExpressionContext<'_>,
        table: &str,
        document: &Document,
    ) -> Result<Document, SQLError> {
        self.command_keys(expressions, table, document, None)
    }

    pub(crate) fn command_keys(
        &self,
        expressions: IndexExpressionContext<'_>,
        table: &str,
        document: &Document,
        prepared: Option<&Document>,
    ) -> Result<Document, SQLError> {
        let mut values = Document::new();
        let mut columns = None;
        for (key, index) in self.value_indexes(table).filter(|(_, index)| {
            index.method == Some(HASH.oid)
                || index.uses_comparator()
                || index.definition.unique
                || index.definition.predicate.is_some()
                || index.keys.iter().any(|key| key.column().is_none())
        }) {
            let collations = index.bound_collations(expressions, &mut columns)?;
            if index.stores_tuple(&collations) {
                values.insert(
                    key.clone(),
                    expression_value(
                        index,
                        expressions,
                        &collations,
                        table,
                        document,
                        prepared.and_then(|values| values.get(key)),
                    )?,
                );
            }
        }
        Ok(values)
    }
}

fn expression_value(
    index: &PreparedIndex,
    expressions: IndexExpressionContext<'_>,
    collations: &KeyCollations,
    table: &str,
    document: &Document,
    prepared: Option<&Value>,
) -> Result<Value, SQLError> {
    if let Some(key) = prepared {
        return Ok(key.clone());
    }
    if index_predicate_accepts(
        expressions,
        table,
        index.definition.predicate.as_deref(),
        document,
    )? {
        let values = index_key_values(expressions, table, &index.keys, document)?;
        index_tuple(index, values, collations, expressions)
    } else {
        Ok(Value::Null)
    }
}

fn index_tuple(
    index: &PreparedIndex,
    values: Vec<Value>,
    collations: &KeyCollations,
    expressions: IndexExpressionContext<'_>,
) -> Result<Value, SQLError> {
    if index.method == Some(HASH.oid) {
        let [value] = values.as_slice() else {
            return Err(SQLError::Internal("invalid hash index key width".into()));
        };
        if matches!(value, Value::Null) {
            return Ok(Value::Null);
        }
        let catalog = expressions
            .values
            .map(|catalog| catalog as &dyn uqa_sql::expr::SQLValueCatalog);
        let support = index.hash_support(catalog)?;
        return index.bucket(
            support,
            value,
            collations.get(0),
            catalog,
            &expressions.control,
        );
    }
    // A declared comparator consumes the original tuple, including the
    // exact text under a non-deterministic collation.
    if index.uses_comparator() {
        return Ok(Value::Row(values.into()));
    }
    let selected = crate::distinct::key_equality_values(
        &values,
        collations,
        expressions
            .values
            .map(|catalog| catalog as &dyn uqa_sql::expr::SQLValueCatalog),
        &expressions.control,
    )?;
    let tuple = match selected {
        std::borrow::Cow::Borrowed(_) => values,
        std::borrow::Cow::Owned(selected) => selected,
    };
    Ok(Value::Row(tuple.into()))
}

pub mod build;
mod equality;
mod hash;
pub use equality::{EqualityKey, EqualityProbe, EqualityTerms};
mod capture;

mod comparison;
pub use comparison::ComparisonOrders;
pub mod hydration;
pub mod rebuild;
mod update;
pub mod versions;

#[cfg(test)]
mod tests;
