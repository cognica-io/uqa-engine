//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Remove physical column data through retained table generations and ordered catalog publication.
use crate::catalog::index::{index_references_column, registry::CatalogIndexes};
use crate::schema::{columns::removal::ColumnRemovalViews, constraints::ConstraintModes};
use std::{
    collections::BTreeSet,
    ops::{Deref, DerefMut},
};
use uqa_core::memory::RetainedValue;
use uqa_core::{DocId, RelationIdentity};
use uqa_sql::{
    ast::{ColumnDef, ForeignKey, TableCheck, TableKeyConstraint},
    catalog::events::PreparedRuleColumnDrop,
    schema::columns::removal_metadata::{self, ColumnDependencyEntries, ColumnDependencyState},
};
use uqa_storage::{document_store::Document, StorageBackendError, StorageBackendResult};
pub type SchemaWrite<'a, T> = Box<dyn DerefMut<Target = Vec<T>> + 'a>;
pub trait DefinitionWrite<T> {
    fn value(&self) -> &T;
    fn publish(&mut self, value: T) -> StorageBackendResult<()>;
}
pub type VectorIndexesWrite<'a> =
    Box<dyn DerefMut<Target = uqa_storage::vector_index::VectorIndexes> + 'a>;
pub type IndexRowsRead<'a> =
    Box<dyn Deref<Target = crate::catalog::index::registry::CatalogIndexes> + 'a>;
pub type IndexRowsWrite<'a> =
    Box<dyn DerefMut<Target = crate::catalog::index::registry::CatalogIndexes> + 'a>;
/// One retained relation generation for the entire schema and physical-field removal.
pub trait ColumnDropTable: ColumnDependencyState {
    fn object_id(&self) -> [u8; 16];
    fn clear_value_indexes(&self) -> StorageBackendResult<()>;
    fn write_columns(&self) -> Box<dyn DefinitionWrite<Vec<ColumnDef>> + '_>;
    fn publish_dropped_attribute(
        &self,
        column: &str,
        dropped: uqa_sql::catalog::relation_attributes::DroppedAttribute,
    ) -> StorageBackendResult<()>;
    fn hierarchy(&self) -> uqa_sql::ast::TableHierarchy;
    fn publish_hierarchy(
        &self,
        hierarchy: uqa_sql::ast::TableHierarchy,
    ) -> StorageBackendResult<()>;
    fn write_checks(&self) -> Box<dyn DefinitionWrite<Vec<TableCheck>> + '_>;
    fn write_keys(&self) -> SchemaWrite<'_, TableKeyConstraint>;
    fn write_foreign_keys(&self) -> SchemaWrite<'_, ForeignKey>;
    fn remove_text_field(&self, column: &str);
    fn write_vector_indexes(&self) -> VectorIndexesWrite<'_>;
    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>>;
    fn document(&self, id: DocId) -> StorageBackendResult<Option<Document>>;
    fn persist_drop(&self, table: &str, column: &str) -> StorageBackendResult<()>;
    fn mark_statistics_dirty(&self, table: &str) -> StorageBackendResult<()>;
}
pub trait ColumnDropCatalog {
    fn resolve_table(&self, table: &str, action: &str) -> StorageBackendResult<Option<String>>;
    fn table(&self, table: &str) -> StorageBackendResult<Option<Box<dyn ColumnDropTable + '_>>>;
    fn entries(&self) -> ColumnDependencyEntries<'_>;
}
pub trait ColumnDropIndexes:
    crate::schema::indexes::registry::statistics::IndexStatisticsPublication
{
    fn read_indexes(&self) -> IndexRowsRead<'_>;
    fn write_indexes(&self) -> IndexRowsWrite<'_>;
    fn drop_catalog_index(&self, name: &RelationIdentity) -> StorageBackendResult<()>;
    fn remove_value_index(
        &self,
        table: &str,
        key: &uqa_storage::ValueIndexKey,
    ) -> StorageBackendResult<()>;
    fn field_analyzers(
        &self,
    ) -> RetainedValue<uqa_storage::analyzer_binding::registry::FieldAnalyzerCatalog>;
    fn publish_field_analyzers(
        &self,
        catalog: uqa_storage::analyzer_binding::registry::FieldAnalyzerCatalog,
    );
    fn refresh_value_indexes(&self, table: &str) -> StorageBackendResult<()>;
}
pub trait ColumnDropRows {
    fn rewrite(&self, table: &str, id: DocId, document: Document) -> Result<(), uqa_sql::SQLError>;
}
pub trait ColumnDropRules {
    fn prepare(&self, table: &str, column: &str) -> StorageBackendResult<PreparedRuleColumnDrop>;
    fn finish(&self, prepared: PreparedRuleColumnDrop) -> StorageBackendResult<()>;
}
pub trait ColumnDropSequences: crate::schema::sequences::removal::SequenceRemovalInputs {
    fn owned_by_column(
        &self,
        table: [u8; 16],
        column: [u8; 16],
    ) -> StorageBackendResult<BTreeSet<String>>;
}
pub struct ColumnDropPublicationContext<'a> {
    pub registry: crate::schema::indexes::registry::IndexRegistryContext<'a>,
    pub catalog: &'a dyn ColumnDropCatalog,
    pub indexes: &'a dyn ColumnDropIndexes,
    pub rows: &'a dyn ColumnDropRows,
    pub rules: &'a dyn ColumnDropRules,
    pub sequences: &'a dyn ColumnDropSequences,
    pub views: &'a dyn ColumnRemovalViews,
    pub modes: &'a dyn ConstraintModes,
}
/// Remove one column with its indexes, keys, checks and data. The sequences it owns and what depends on it have been removed.
pub fn drop_column(
    context: &ColumnDropPublicationContext<'_>,
    table: &str,
    column: &str,
) -> StorageBackendResult<bool> {
    let Some(table_name) = context
        .catalog
        .resolve_table(table, "ALTER TABLE DROP COLUMN")?
    else {
        return Ok(false);
    };
    let Some(state) = context.catalog.table(table)? else {
        return Ok(false);
    };
    if !state
        .columns()
        .iter()
        .any(|candidate| candidate.name == column)
    {
        return Ok(false);
    }
    let column_object_id = state
        .columns()
        .iter()
        .find(|candidate| candidate.name == column)
        .and_then(|candidate| candidate.object_id)
        .ok_or_else(|| {
            StorageBackendError::Other(format!(
                "column `{table_name}`.`{column}` has no object identity"
            ))
        })?;
    let owned_sequences = context
        .sequences
        .owned_by_column(state.object_id(), column_object_id)?;
    if !owned_sequences.is_empty() {
        return Err(StorageBackendError::Other(format!(
            "column `{table_name}`.`{column}` still owns sequence(s) `{}`",
            owned_sequences.into_iter().collect::<Vec<_>>().join("`, `")
        )));
    }
    preflight_dependencies(context, &table_name, column)?;
    let index_removal = prepare_index_removal(context.indexes, &table_name, column)?;
    let prepared_rule_drop = context.rules.prepare(&table_name, column)?;
    let mut analyzers = context.indexes.field_analyzers().as_ref().clone();
    analyzers.remove(&(table_name.clone(), column.to_owned()))?;
    crate::schema::indexes::diskann::retire_column(&context.registry, &table_name, column)?;
    let mut hierarchy = state.hierarchy();
    let dropped = dropped_attribute(context.catalog, state.as_ref(), column, &hierarchy)?;
    state.clear_value_indexes()?;
    state.publish_dropped_attribute(column, dropped)?;
    uqa_sql::schema::columns::publication::remove_local_column(&mut hierarchy, column);
    state.publish_hierarchy(hierarchy)?;
    let mut columns = state.write_columns();
    let mut next_columns = columns.value().clone();
    let retained_checks = removal_metadata::remove_column_declarations(&mut next_columns, column);
    {
        let mut checks = state.write_checks();
        let mut next_checks = checks.value().clone();
        next_checks.extend(retained_checks);
        removal_metadata::remove_column_checks(&mut next_checks, column);
        checks.publish(next_checks)?;
    }
    removal_metadata::remove_column_keys(&mut next_columns, &mut state.write_keys(), column);
    columns.publish(next_columns)?;
    drop(columns);
    removal_metadata::remove_column_foreign_keys(&mut state.write_foreign_keys(), column);
    state.remove_text_field(column);
    {
        let mut vectors = state.write_vector_indexes();
        if let Some(mut index) = vectors.live_mut()?.remove(column)? {
            if index.index_kind() != "diskann" {
                index.clear()?;
            }
        }
    }
    index_removal.publish(context.indexes, &table_name)?;
    context.indexes.publish_field_analyzers(analyzers);
    for id in state.doc_ids()? {
        let Some(mut document) = state.document(id)? else {
            continue;
        };
        if document.remove(column).is_some() {
            context
                .rows
                .rewrite(&table_name, id, document)
                .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        }
    }
    state.persist_drop(&table_name, column)?;
    context.rules.finish(prepared_rule_drop)?;
    state.mark_statistics_dirty(&table_name)?;
    context.indexes.refresh_value_indexes(&table_name)?;
    context
        .modes
        .prune()
        .map_err(|error| StorageBackendError::Other(error.to_string()))?;
    Ok(true)
}
fn dropped_attribute(
    catalog: &dyn ColumnDropCatalog,
    state: &dyn ColumnDropTable,
    column: &str,
    hierarchy: &uqa_sql::ast::TableHierarchy,
) -> StorageBackendResult<uqa_sql::catalog::relation_attributes::DroppedAttribute> {
    let entries = catalog.entries();
    let inheritance_count = entries
        .iter()
        .filter(|(name, parent)| {
            hierarchy.parents.contains(name)
                && parent
                    .columns()
                    .iter()
                    .any(|candidate| candidate.name == column)
        })
        .count();
    let is_local = if hierarchy.local_columns.is_empty() {
        inheritance_count == 0
    } else {
        hierarchy.local_columns.iter().any(|name| name == column)
    };
    {
        let columns = state.columns();
        let (position, definition) = columns
            .iter()
            .enumerate()
            .find(|(_, definition)| definition.name == column)
            .ok_or_else(|| StorageBackendError::Other("dropped column disappeared".into()))?;
        uqa_sql::catalog::relation_attributes::DroppedAttribute::from_column(
            definition,
            position,
            is_local,
            i64::try_from(inheritance_count).map_err(|_| {
                StorageBackendError::Other("attribute inheritance count overflow".into())
            })?,
        )
        .map_err(|error| StorageBackendError::backend("dropped attribute", error))
    }
}

pub fn preflight_dependencies(
    context: &ColumnDropPublicationContext<'_>,
    table_name: &str,
    column: &str,
) -> StorageBackendResult<()> {
    let views = context.views.dependents(table_name, column)?;
    if !views.is_empty() {
        return Err(StorageBackendError::Other(format!(
            "ALTER TABLE DROP COLUMN `{table_name}`.`{column}` rejected: dependent view(s) {}",
            views.join(", ")
        )));
    }
    let target =
        RelationIdentity::from_legacy_name(table_name).map_err(StorageBackendError::Other)?;
    let entries = context.catalog.entries();
    removal_metadata::validate_column_dependencies(&target, table_name, column, &entries)
        .map_err(StorageBackendError::Other)?;
    // Inspect owned index metadata before the first mutation; retain the catalog read guard for the scan.
    for row in context.indexes.read_indexes().values() {
        if row.table_name == table_name {
            let _ = index_references_column(row, column)?;
        }
    }
    Ok(())
}
struct PreparedIndexRemoval {
    changes: crate::schema::indexes::registry::statistics::IndexLifetimes,
    rows: CatalogIndexes,
    removals: Vec<(RelationIdentity, uqa_storage::ValueIndexKey)>,
}

fn prepare_index_removal(
    indexes: &dyn ColumnDropIndexes,
    table: &str,
    column: &str,
) -> StorageBackendResult<PreparedIndexRemoval> {
    let rows = indexes.read_indexes();
    let mut candidate = rows.clone();
    let mut changes = crate::schema::indexes::registry::statistics::IndexLifetimes::default();
    let mut removals = Vec::new();
    for (name, row) in rows.iter() {
        if row.table_name == table && index_references_column(row, column)? {
            let definition = crate::catalog::index::index_definition(row)?;
            let identity = definition.catalog.ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "index `{}` has no physical identity",
                    name.qualified_name()
                ))
            })?;
            changes.removed(identity.identity)?;
            candidate.remove(name)?;
            removals.push((
                name.clone(),
                uqa_storage::ValueIndexKey::Index(identity.physical_key),
            ));
        }
    }
    Ok(PreparedIndexRemoval {
        changes,
        rows: candidate,
        removals,
    })
}

impl PreparedIndexRemoval {
    fn publish(self, indexes: &dyn ColumnDropIndexes, table: &str) -> StorageBackendResult<()> {
        if self.removals.is_empty() {
            return Ok(());
        }
        for (name, physical_key) in self.removals {
            indexes.drop_catalog_index(&name)?;
            indexes.remove_value_index(table, &physical_key)?;
        }
        **indexes.write_indexes() = self.rows;
        self.changes.publish(indexes);
        Ok(())
    }
}
