//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind schema publication to one retained table generation and its catalog backend.
use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_execution::schema::publication::{
    SchemaPublicationContext, TableSchemaCatalog, TableSchemaState,
};
use uqa_sql::ast::{ColumnDef, TableConstraintSet};
use uqa_storage::{StorageBackendError, StorageBackendResult};

impl Engine {
    /// Give the foreign keys that reference partitioned tables the constraints they derive on the referenced partitions, which earlier releases did not record, when a writer opens the database.
    pub(crate) fn repair_derived_constraints_on_open(&self) -> StorageBackendResult<()> {
        let needed =
            uqa_execution::schema::publication::referenced_partitions::derived_constraints_need_repair(
                &self.schema_publication_context(),
            )
            .map_err(|error| uqa_storage::StorageBackendError::backend("derived constraint repair", error))?;
        if !needed {
            return Ok(());
        }
        self.with_implicit_storage_transaction(|engine| {
            uqa_execution::schema::publication::referenced_partitions::repair_derived_constraints(
                &engine.schema_publication_context(),
            )
            .map_err(|error| {
                uqa_storage::StorageBackendError::backend("derived constraint repair", error)
            })
        })
    }

    pub(crate) fn schema_publication_context(&self) -> SchemaPublicationContext<'_> {
        SchemaPublicationContext {
            catalog: self,
            changes: self,
            types: self,
            bindings: self.schema_dependency_binding_context(),
            identities: self.catalog_identity_reservation_context(),
            indexes: self.index_registry_context(),
            partitions: self.partition_context(),
            referencing: self,
        }
    }
}
impl uqa_execution::schema::publication::referenced_partitions::ReferencingTableAccess for Engine {
    fn table_names(&self) -> StorageBackendResult<Vec<String>> {
        self.table_names_in_execution()
    }
    fn lock_relation(
        &self,
        table: &str,
        mode: uqa_execution::row_locks::RelationLockMode,
    ) -> Result<(), uqa_sql::SQLError> {
        Engine::lock_relation(self, table, mode)
    }
}
struct SchemaTableBinding<'a> {
    engine: &'a Engine,
    name: String,
    state: Arc<TableState>,
}

impl SchemaTableBinding<'_> {
    fn persist_definition(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
        kind: uqa_execution::catalog::definition_revision::TablePublicationKind,
    ) -> StorageBackendResult<()> {
        let mut security = self.state.security();
        let placed = uqa_execution::catalog::identity::tuple_heap::place_declared_attributes(
            &mut security.tuple_locations,
            columns.iter().map(|column| column.name.as_str()),
            self.engine,
        )?;
        self.engine.try_save_table_schema_candidate(
            &self.name,
            &self.state,
            columns,
            constraints,
            &security,
            kind,
        )?;
        if placed {
            self.state.security.write().tuple_locations = security.tuple_locations;
        }
        Ok(())
    }
}
impl TableSchemaCatalog for Engine {
    fn resolve_table_name(&self, name: &str) -> StorageBackendResult<Option<String>> {
        self.try_resolve_table_name(name)
    }
    fn table_state(
        &self,
        canonical: &str,
    ) -> StorageBackendResult<Option<Box<dyn TableSchemaState + '_>>> {
        self.try_table(canonical).map(|state| {
            state.map(|state| {
                Box::new(SchemaTableBinding {
                    engine: self,
                    name: canonical.to_string(),
                    state,
                }) as Box<dyn TableSchemaState>
            })
        })
    }
}
impl TableSchemaState for SchemaTableBinding<'_> {
    fn object_id(&self) -> [u8; 16] {
        self.state.object_id()
    }
    fn dependency_constraints(&self) -> TableConstraintSet {
        TableConstraintSet {
            checks: self.state.table_checks.read().clone(),
            foreign_keys: self.state.foreign_keys.read().clone(),
            key_constraints: self.state.key_constraints.read().clone(),
            hierarchy: self.state.hierarchy.read().clone(),
            columns_declared: None,
            persistence: self.state.persistence,
            on_commit: self.state.on_commit,
            catalog_oids: self.state.recorded_catalog_oids(),
            row_type_array_name: self.state.row_type_array_name.read().clone(),
            dropped_attributes: self.state.dropped_attributes.read().clone(),
        }
    }
    fn publish_expressions(
        &self,
        columns: &[ColumnDef],
        checks: &[uqa_sql::ast::TableCheck],
    ) -> StorageBackendResult<()> {
        self.state.columns.write().publish(columns.to_vec())?;
        self.state.table_checks.write().publish(checks.to_vec())?;
        Ok(())
    }

    fn write_columns(
        &self,
    ) -> Box<dyn uqa_execution::schema::publication::columns::ColumnSchemaWrite + '_> {
        Box::new(SchemaColumnWrite {
            columns: self.state.columns.write(),
        })
    }
    fn persist_columns(&self, columns: &[ColumnDef]) -> StorageBackendResult<()> {
        self.engine
            .try_save_table_schema_with_columns(&self.name, &self.state, columns)
    }
    fn constraint_header(&self) -> TableConstraintSet {
        TableConstraintSet {
            columns_declared: Some(*self.state.columns_declared.read()),
            persistence: self.state.persistence,
            on_commit: self.state.on_commit,
            hierarchy: self.state.hierarchy.read().clone(),
            catalog_oids: self.state.recorded_catalog_oids(),
            row_type_array_name: self.state.row_type_array_name.read().clone(),
            dropped_attributes: self.state.dropped_attributes.read().clone(),
            ..TableConstraintSet::default()
        }
    }
    fn publish_constraints(
        &self,
        columns: Vec<ColumnDef>,
        constraints: TableConstraintSet,
    ) -> StorageBackendResult<()> {
        *self.state.row_type_array_name.write() = constraints.row_type_array_name;
        *self.state.dropped_attributes.write() = constraints.dropped_attributes;
        self.state.columns.write().publish(columns)?;
        self.state
            .table_checks
            .write()
            .publish(constraints.checks)?;
        *self.state.foreign_keys.write() = constraints.foreign_keys;
        *self.state.key_constraints.write() = constraints.key_constraints;
        self.state
            .hierarchy
            .write()
            .publish(constraints.hierarchy)?;
        Ok(())
    }

    fn key_constraints(&self) -> Vec<uqa_sql::ast::TableKeyConstraint> {
        self.state.key_constraints.read().clone()
    }
    fn hierarchy(&self) -> uqa_sql::ast::TableHierarchy {
        self.state.hierarchy.read().clone()
    }
    fn publish_hierarchy(
        &self,
        hierarchy: uqa_sql::ast::TableHierarchy,
    ) -> StorageBackendResult<()> {
        self.state.hierarchy.write().publish(hierarchy)?;
        Ok(())
    }
    fn columns(&self) -> Vec<ColumnDef> {
        self.state.columns.read().clone()
    }
    fn constraints(&self) -> TableConstraintSet {
        TableConstraintSet {
            columns_declared: Some(*self.state.columns_declared.read()),
            persistence: self.state.persistence,
            on_commit: self.state.on_commit,
            checks: self.state.table_checks.read().clone(),
            foreign_keys: self.state.foreign_keys.read().clone(),
            key_constraints: self.state.key_constraints.read().clone(),
            hierarchy: self.state.hierarchy.read().clone(),
            catalog_oids: self.state.recorded_catalog_oids(),
            row_type_array_name: self.state.row_type_array_name.read().clone(),
            dropped_attributes: self.state.dropped_attributes.read().clone(),
        }
    }
    fn columns_declared(&self) -> bool {
        *self.state.columns_declared.read()
    }
    fn mark_statistics_dirty(&self) -> StorageBackendResult<()> {
        self.engine.mark_column_stats_dirty(&self.name, &self.state)
    }
    fn queue_constraint_publication(&self) -> StorageBackendResult<()> {
        if self.state.persistence != uqa_sql::ast::RelationPersistence::Temporary {
            if let Some(catalog) = self.engine.storage.catalog.as_ref() {
                uqa_execution::catalog::tuples::publication::queue_relation(
                    catalog.as_ref(),
                    &uqa_core::RelationIdentity::from_legacy_name(&self.name)
                        .map_err(StorageBackendError::Other)?,
                    self.state.object_id(),
                    true,
                )?;
            }
        }
        Ok(())
    }
    fn persist_candidate(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()> {
        self.persist_definition(
            columns,
            constraints,
            uqa_execution::catalog::definition_revision::TablePublicationKind::Definition,
        )
    }
    fn persist_expression_names(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()> {
        self.engine.try_save_table_schema_candidate(
            &self.name,
            &self.state,
            columns,
            constraints,
            &self.state.security(),
            uqa_execution::catalog::definition_revision::TablePublicationKind::ExpressionNames,
        )
    }
    fn persist_declaration(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()> {
        self.persist_definition(
            columns,
            constraints,
            uqa_execution::catalog::definition_revision::TablePublicationKind::Declaration,
        )
    }
    fn publish_columns(
        &self,
        columns_declared: bool,
        columns: Vec<ColumnDef>,
        constraints: TableConstraintSet,
    ) -> StorageBackendResult<()> {
        *self.state.row_type_array_name.write() = constraints.row_type_array_name;
        *self.state.dropped_attributes.write() = constraints.dropped_attributes;
        *self.state.columns_declared.write() = columns_declared;
        self.state.columns.write().publish(columns)?;
        self.state
            .table_checks
            .write()
            .publish(constraints.checks)?;
        *self.state.foreign_keys.write() = constraints.foreign_keys;
        *self.state.key_constraints.write() = constraints.key_constraints;
        Ok(())
    }
    fn persist_next_id(&self) -> StorageBackendResult<()> {
        self.engine.persist_next_id(&self.name)
    }
    fn refresh_value_indexes(&self) -> StorageBackendResult<()> {
        self.engine.refresh_value_indexes_for_table(&self.name)
    }
}

impl uqa_execution::schema::publication::SchemaWriteTransaction for Engine {
    fn with_schema_write(
        &self,
        write: uqa_execution::schema::publication::SchemaWrite<'_>,
    ) -> StorageBackendResult<()> {
        self.with_implicit_storage_transaction(|engine| {
            write(&engine.schema_publication_context())?;
            engine.publish_catalog_constraint_tuples().map_err(|error| {
                uqa_storage::StorageBackendError::backend("constraint publication", error)
            })
        })
    }
}

struct SchemaColumnWrite<'a> {
    columns: crate::state::TableDefinitionWrite<'a, Vec<ColumnDef>>,
}
impl uqa_execution::schema::publication::columns::ColumnSchemaWrite for SchemaColumnWrite<'_> {
    fn columns(&self) -> &[ColumnDef] {
        &self.columns
    }
    fn publish(&mut self, columns: Vec<ColumnDef>) -> StorageBackendResult<()> {
        self.columns.publish(columns)
    }
}

impl Engine {
    pub(crate) fn schema_dependency_publication_context(
        &self,
    ) -> uqa_execution::schema::publication::dependencies::SchemaDependencyPublicationContext<'_>
    {
        uqa_execution::schema::publication::dependencies::SchemaDependencyPublicationContext {
            tables: self,
            foreign: self,
            changes: self,
        }
    }
}
impl uqa_execution::schema::publication::dependencies::LoadedTableSchemas for Engine {
    fn table_schemas(
        &self,
    ) -> Vec<uqa_execution::schema::publication::dependencies::LoadedTableSchema<'_>> {
        self.table_entries()
            .into_iter()
            .map(|(name, state)| {
                (
                    name.clone(),
                    Box::new(SchemaTableBinding {
                        engine: self,
                        name,
                        state,
                    }) as Box<dyn TableSchemaState>,
                )
            })
            .collect()
    }
}
impl uqa_execution::schema::publication::dependencies::ForeignSchemaPublication for Engine {
    fn foreign_catalog(&self) -> uqa_execution::catalog::foreign::ForeignCatalog {
        self.durable.foreign_catalog.read().clone()
    }
    fn persist_foreign_table(
        &self,
        relation: &uqa_core::RelationIdentity,
        table: &uqa_execution::catalog::foreign::StoredForeignTable,
    ) -> StorageBackendResult<()> {
        self.foreign_definition_context()
            .persist_foreign_table_definition(relation, table)
    }
    fn publish_foreign_tables(
        &self,
        catalog: uqa_execution::catalog::foreign::ForeignCatalog,
        updates: Vec<(
            uqa_core::RelationIdentity,
            uqa_execution::catalog::foreign::StoredForeignTable,
        )>,
    ) {
        *self.durable.foreign_catalog.write() = catalog;
        for (_, table) in updates {
            self.note_prepared_catalog_change(
                uqa_execution::statement::prepared::invalidation::PreparedCatalogChange::Relation(
                    table.relation_oids().relation,
                ),
            );
        }
    }
}
impl uqa_execution::schema::publication::dependencies::CatalogPublicationChanges for Engine {
    fn prepared_relation_changed(&self, relation: &uqa_core::RelationIdentity) {
        self.note_prepared_relation_change(relation);
    }
    fn prepared_catalog_changed(
        &self,
        change: uqa_execution::statement::prepared::invalidation::PreparedCatalogChange,
    ) {
        self.note_prepared_catalog_change(change);
    }
    fn table_catalog_changed(&self) {
        self.note_table_catalog_changed();
    }
    fn catalog_registry_changed(&self) {
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn view_sequence_rewrite_context(
        &self,
    ) -> uqa_execution::schema::sequences::dependencies::ViewSequenceRewriteContext<'_> {
        uqa_execution::schema::sequences::dependencies::ViewSequenceRewriteContext {
            views: self,
            changes: self,
        }
    }
}
impl uqa_execution::schema::sequences::dependencies::ViewCatalogPublication for Engine {
    fn synchronize_catalog(&self) -> StorageBackendResult<()> {
        self.synchronize_catalog_registries()
    }
    fn view_definitions(
        &self,
    ) -> uqa_execution::schema::sequences::dependencies::ViewDefinitionsRead<'_> {
        Box::new(self.durable.views.read())
    }
    fn has_catalog(&self) -> bool {
        self.storage.catalog.is_some()
    }
    fn save_view_row(&self, row: &uqa_storage::ViewRow) -> StorageBackendResult<()> {
        uqa_execution::catalog::view::ViewPublication::save_view(self, row)
    }
    fn publish_views(&self, next: uqa_sql::catalog::stored_view::ViewDefinitions) {
        *self.durable.views.write() = next;
    }
}
