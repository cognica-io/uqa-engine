//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the physical relation and its actual metadata/index guards during column deletion.
use crate::{Engine, TableState};
use std::{collections::BTreeSet, sync::Arc};
use uqa_core::memory::RetainedValue;
use uqa_core::{DocId, RelationIdentity};
use uqa_execution::schema::publication::removal::{
    ColumnDropCatalog, ColumnDropIndexes, ColumnDropPublicationContext, ColumnDropRules,
    ColumnDropSequences, ColumnDropTable, IndexRowsRead, IndexRowsWrite, SchemaWrite,
    VectorIndexesWrite,
};
use uqa_sql::{
    ast::{ColumnDef, ForeignKey, TableCheck, TableKeyConstraint},
    catalog::events::PreparedRuleColumnDrop,
    schema::columns::removal_metadata::{
        ColumnDependencyEntries, ColumnDependencyState, ColumnsRead, ForeignKeysRead,
        KeyConstraintsRead,
    },
    SQLError,
};
use uqa_storage::{document_store::Document, StorageBackendResult, ValueIndexKey};
impl Engine {
    pub(crate) fn column_drop_publication_context(&self) -> ColumnDropPublicationContext<'_> {
        ColumnDropPublicationContext {
            registry: self.index_registry_context(),
            catalog: self,
            indexes: self,
            rows: self,
            rules: self,
            sequences: self,
            views: self,
            modes: self,
        }
    }
}
struct ColumnDropBinding<'a> {
    engine: &'a Engine,
    state: Arc<TableState>,
}
struct ColumnDependencyBinding(Arc<TableState>);
impl ColumnDependencyState for ColumnDependencyBinding {
    fn columns(&self) -> ColumnsRead<'_> {
        Box::new(self.0.columns.read())
    }
    fn foreign_keys(&self) -> ForeignKeysRead<'_> {
        Box::new(self.0.foreign_keys.read())
    }
    fn key_constraints(&self) -> KeyConstraintsRead<'_> {
        Box::new(self.0.key_constraints.read())
    }
}
impl ColumnDependencyState for ColumnDropBinding<'_> {
    fn columns(&self) -> ColumnsRead<'_> {
        Box::new(self.state.columns.read())
    }
    fn foreign_keys(&self) -> ForeignKeysRead<'_> {
        Box::new(self.state.foreign_keys.read())
    }
    fn key_constraints(&self) -> KeyConstraintsRead<'_> {
        Box::new(self.state.key_constraints.read())
    }
}
impl ColumnDropCatalog for Engine {
    fn resolve_table(&self, table: &str, action: &str) -> StorageBackendResult<Option<String>> {
        self.resolve_table_ddl_target(table, action)
    }
    fn table(&self, table: &str) -> StorageBackendResult<Option<Box<dyn ColumnDropTable + '_>>> {
        self.try_table(table).map(|state| {
            state.map(|state| {
                Box::new(ColumnDropBinding {
                    engine: self,
                    state,
                }) as Box<dyn ColumnDropTable>
            })
        })
    }
    fn entries(&self) -> ColumnDependencyEntries<'_> {
        self.table_entries()
            .into_iter()
            .map(|(name, state)| {
                (
                    name,
                    Box::new(ColumnDependencyBinding(state)) as Box<dyn ColumnDependencyState>,
                )
            })
            .collect()
    }
}
impl ColumnDropTable for ColumnDropBinding<'_> {
    fn object_id(&self) -> [u8; 16] {
        self.state.object_id()
    }
    fn clear_value_indexes(&self) -> StorageBackendResult<()> {
        self.state.value_indexes.write().clear()
    }
    fn publish_dropped_attribute(
        &self,
        column: &str,
        dropped: uqa_sql::catalog::relation_attributes::DroppedAttribute,
    ) -> StorageBackendResult<()> {
        use uqa_execution::catalog::identity::tuple_heap::{
            RelationTupleAllocator, RelationTupleKind,
        };
        let location = self
            .engine
            .allocate_relation_tuple(RelationTupleKind::Attribute)?;
        self.engine
            .update_column_statistics_binding(&self.state, column, None)?;
        self.state
            .security
            .write()
            .drop_attribute(column, &dropped, location);
        self.state.dropped_attributes.write().push(dropped);
        Ok(())
    }
    fn hierarchy(&self) -> uqa_sql::ast::TableHierarchy {
        self.state.hierarchy.read().clone()
    }
    fn publish_hierarchy(
        &self,
        hierarchy: uqa_sql::ast::TableHierarchy,
    ) -> StorageBackendResult<()> {
        self.state.hierarchy.write().publish(hierarchy)
    }
    fn write_columns(
        &self,
    ) -> Box<dyn uqa_execution::schema::publication::removal::DefinitionWrite<Vec<ColumnDef>> + '_>
    {
        Box::new(self.state.columns.write())
    }
    fn write_checks(
        &self,
    ) -> Box<dyn uqa_execution::schema::publication::removal::DefinitionWrite<Vec<TableCheck>> + '_>
    {
        Box::new(self.state.table_checks.write())
    }
    fn write_keys(&self) -> SchemaWrite<'_, TableKeyConstraint> {
        Box::new(self.state.key_constraints.write())
    }
    fn write_foreign_keys(&self) -> SchemaWrite<'_, ForeignKey> {
        Box::new(self.state.foreign_keys.write())
    }
    fn remove_text_field(&self, column: &str) {
        self.state
            .fts_fields
            .write()
            .retain(|field| field != column);
    }
    fn write_vector_indexes(&self) -> VectorIndexesWrite<'_> {
        Box::new(self.state.vector_indexes.write())
    }
    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        self.state.document_store.read().doc_ids()
    }
    fn document(&self, id: DocId) -> StorageBackendResult<Option<Document>> {
        self.state.document_store.read().get(id)
    }
    fn persist_drop(&self, table: &str, column: &str) -> StorageBackendResult<()> {
        if let Some(catalog) = self.engine.storage.catalog.as_ref() {
            catalog.drop_column_data(table, column)?;
            Engine::drop_column_stats_extensions(
                catalog.as_ref(),
                table,
                self.state.object_id(),
                column,
            )?;
        }
        self.engine.try_save_table_schema(table, &self.state)
    }
    fn mark_statistics_dirty(&self, table: &str) -> StorageBackendResult<()> {
        self.engine.mark_column_stats_dirty(table, &self.state)
    }
}
impl ColumnDropIndexes for Engine {
    fn read_indexes(&self) -> IndexRowsRead<'_> {
        Box::new(self.durable.catalog_indexes.read())
    }
    fn write_indexes(&self) -> IndexRowsWrite<'_> {
        Box::new(self.durable.catalog_indexes.write())
    }
    fn drop_catalog_index(&self, name: &RelationIdentity) -> StorageBackendResult<()> {
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog.drop_catalog_index(name)?;
        }
        Ok(())
    }
    fn remove_value_index(&self, table: &str, key: &ValueIndexKey) -> StorageBackendResult<()> {
        if let Some(state) = self.try_table(table)? {
            state.value_indexes.write().remove(key)?;
        }
        Ok(())
    }
    fn field_analyzers(&self) -> RetainedValue<crate::TableFieldAnalyzerRegistry> {
        self.durable.table_field_analyzers.snapshot()
    }
    fn publish_field_analyzers(&self, catalog: crate::TableFieldAnalyzerRegistry) {
        *self.durable.table_field_analyzers.write() = catalog;
    }
    fn refresh_value_indexes(&self, table: &str) -> StorageBackendResult<()> {
        self.refresh_value_indexes_for_table(table)
    }
}
impl uqa_execution::schema::publication::SchemaRowPublication for Engine {
    fn rewrite(&self, table: &str, id: DocId, document: Document) -> Result<(), SQLError> {
        self.rewrite_document_for_schema_change(table, id, document)
    }
}
impl ColumnDropRules for Engine {
    fn prepare(&self, table: &str, column: &str) -> StorageBackendResult<PreparedRuleColumnDrop> {
        self.event_lookup_context()
            .prepare_rule_column_drop(table, column)
            .map_err(|error| {
                uqa_storage::StorageBackendError::backend("prepare rule column removal", error)
            })
    }
    fn finish(&self, prepared: PreparedRuleColumnDrop) -> StorageBackendResult<()> {
        self.event_lifecycle_context()
            .finish_rule_column_drop(prepared)
    }
}
impl ColumnDropSequences for Engine {
    fn owned_by_column(
        &self,
        table: [u8; 16],
        column: [u8; 16],
    ) -> StorageBackendResult<BTreeSet<String>> {
        self.sequence_names_owned_by_column(table, column)
    }
}
