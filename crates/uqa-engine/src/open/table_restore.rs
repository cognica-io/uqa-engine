//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Initial table catalog migration and persistent table hydration.

use super::{
    Analyzer, Arc, BTreeMap, CatalogFacade, Engine, FieldName, PersistentStorageBackend,
    StorageBackendError, StorageBackendResult, TableSchema, TableState, VectorIndex,
};
use crate::state::table_publication_error;
use crate::statistics::MaintenanceState;
use crate::{VectorIndexOpenMode, VectorIndexSpec};
use uqa_execution::schema::indexes::constraint_names::KeyConstraintNames;

impl Engine {
    /// Upgrade stored indexes and declarations in the initial catalog transaction.
    /// Canonical vector keys use the migrated relation namespace.
    pub(super) fn restore_initial_catalog(
        &mut self,
        catalog: &dyn CatalogFacade,
        backend: &Arc<dyn PersistentStorageBackend>,
    ) -> StorageBackendResult<()> {
        backend.migrate_inverted_index_storage()?;
        Self::prepare_catalog_for_initial_restore(catalog)?;
        backend.migrate_vector_storage(catalog)?;
        self.restore_from_catalog(
            catalog,
            backend,
            super::CatalogRestoreMode::InitialMigration,
        )?;
        if let Some(mut locations) = super::CatalogTupleLocations::for_catalog(catalog)? {
            let control = self
                .query_retention_control()
                .map_err(|error| StorageBackendError::backend("tuple location migration", error))?;
            while !locations.advance(self, &control)? {}
            if locations.changed_catalog() {
                self.restore_from_catalog(catalog, backend, super::CatalogRestoreMode::LoadOnly)?;
            }
        }
        let upgraded = uqa_execution::schema::types::relation_arrays::restoration::upgrade(
            catalog,
            &self.restored_catalog_read_view(),
            &self.session_execution_view().relation_name_resolution(),
            &mut || {
                uqa_execution::row_locks::shared_objects::SharedObjectLockSession::next_catalog_oid(
                    self,
                )
            },
        )?;
        if upgraded {
            self.restore_from_catalog(catalog, backend, super::CatalogRestoreMode::LoadOnly)?;
        }
        Ok(())
    }

    pub(super) fn restore_extensions(
        &self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        let installed = uqa_execution::catalog::extensions::persistence::restore(
            catalog,
            self.durable.installed_extensions.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.bind_installed_extensions(installed)?;
        let instances = uqa_execution::catalog::extensions::instances::restore(
            catalog,
            self.durable.model_instances.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .model_instances
            .write()
            .replace_durable(instances);
        let statistics = uqa_execution::catalog::extensions::statistics::restore(
            catalog,
            self.durable.model_statistics.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .model_statistics
            .write()
            .replace_durable(statistics);
        let privileges = uqa_execution::catalog::extensions::privileges::restore(
            catalog,
            self.durable.initial_privileges.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .initial_privileges
            .write()
            .replace_durable(privileges);
        Ok(())
    }

    pub(super) fn bind_installed_extensions(
        &self,
        installed: uqa_sql::catalog::extensions::InstalledExtensions,
    ) -> StorageBackendResult<()> {
        uqa_execution::catalog::extensions::admit(&self.extensions.packages, &installed)?;
        self.durable
            .installed_extensions
            .write()
            .replace_durable(installed);
        Ok(())
    }

    pub(super) fn restore_from_catalog(
        &mut self,
        catalog: &dyn CatalogFacade,
        backend: &Arc<dyn PersistentStorageBackend>,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        self.restore_extensions(catalog)?;
        if !mode.allows_migration() {
            uqa_execution::schema::constraints::restoration::validate_constraint_catalog(catalog)?;
        }
        self.restore_roles_from_metadata(catalog, mode.allows_migration())?;
        self.restore_schemas_from_catalog(catalog, mode)?;
        if mode.allows_migration() {
            uqa_execution::schema::foreign_definitions::migration::migrate_foreign_table_identities(catalog, &self.durable.roles.read())?;
            uqa_execution::schema::sequences::owner_migration::migrate_implicit_sequence_owners(
                catalog,
            )?;
        }
        let schemas = uqa_execution::catalog::security::relation_restoration::restore_tables(
            catalog,
            &self.durable.roles.read(),
            mode.allows_migration(),
        )?;
        let names = KeyConstraintNames::load(catalog)?;
        for (schema, security) in schemas {
            let relation = schema.relation.clone();
            let table = self.load_session_table(catalog, backend, schema, security, &names)?;
            self.storage.tables.write().insert(relation, table)?;
        }
        self.synchronize_partition_identity_watermarks()?;
        if mode.allows_migration() {
            self.verify_integer_key_identities(catalog, backend.as_ref())?;
            for (relation, table) in self.storage.tables.read().iter() {
                let allocator = self.table_identifier_allocator(table)?;
                if allocator.is_durable() {
                    allocator.persist(
                        catalog,
                        &relation.qualified_name(),
                        &mut table.next_id.write(),
                    )?;
                }
            }
            self.migrate_graph_access_metadata(catalog)?;
        }
        self.restore_graphs_from_catalog(catalog)?;
        self.restore_engine_registries_from_catalog(catalog, mode)?;
        uqa_execution::schema::types::relation_arrays::restoration::validate(
            &self.restored_catalog_read_view(),
        )?;
        Ok(())
    }

    /// Perform catalog mutations that are permitted only while opening a new
    /// engine session. Every later snapshot/reload path is deliberately
    /// load-only so a read transaction or rollback cannot commit a repair.
    fn prepare_catalog_for_initial_restore(
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        catalog.migrate_relation_namespace()?;
        let schemas = catalog.load_schema_rows()?;
        for schema in &schemas {
            Self::validate_stored_schema_name(schema.name())?;
        }
        // Bootstrap once; an initialized database may legitimately have dropped public.
        if catalog
            .get_metadata("sql_schema_catalog_initialized")?
            .is_none()
        {
            if !schemas.iter().any(|schema| schema.name() == "public") {
                catalog.save_schema_row(&uqa_storage::SchemaRow::bootstrap("public"))?;
            }
            catalog.set_metadata("sql_schema_catalog_initialized", "true")?;
        }
        Self::migrate_table_identities(catalog)?;
        Self::migrate_constraint_names_from_metadata(catalog)?;
        uqa_execution::catalog::sequence::restoration::migrate_legacy_sequences_from_metadata(
            catalog,
            crate::new_sequence_object_id,
        )?;
        uqa_execution::catalog::sequence::restoration::migrate_sequence_identities(
            catalog,
            crate::new_sequence_object_id,
        )?;
        // Value records are keyed by the identities assigned above.
        catalog.migrate_sequence_values()?;
        uqa_execution::catalog::type_identity_restoration::upgrade_stored_type_names(catalog)?;
        Ok(())
    }

    fn migrate_table_identities(catalog: &dyn CatalogFacade) -> StorageBackendResult<()> {
        for mut schema in catalog.load_tables()? {
            let mut changed = false;
            if schema.object_id == [0; 16] {
                schema.object_id = crate::new_table_object_id()?;
                changed = true;
            }
            if schema.storage_generation == [0; 16] {
                schema.storage_generation = crate::new_table_storage_generation()?;
                changed = true;
            }
            if !changed {
                continue;
            }
            catalog.save_table(&schema)?;
        }
        Ok(())
    }

    fn migrate_constraint_names_from_metadata(
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        uqa_execution::schema::constraints::restoration::migrate_constraint_catalog(catalog)
    }

    pub(crate) fn decode_table_definition(
        schema: &TableSchema,
        names: Option<&KeyConstraintNames>,
    ) -> StorageBackendResult<(
        Vec<uqa_sql::ast::ColumnDef>,
        uqa_sql::ast::TableConstraintSet,
    )> {
        let table_name = schema.relation.qualified_name();
        let columns = if schema.columns_json.is_empty() {
            Vec::new()
        } else {
            uqa_sql::ast::read_stored_columns_json_uncontrolled(&schema.columns_json)
                .map_err(|error| StorageBackendError::backend("open table columns", error))?
        };
        let constraints = match names {
            Some(names) => names.decode(schema)?,
            None => uqa_sql::ast::read_stored_table_constraints_json_uncontrolled(
                &schema.constraints_json,
            )
            .map_err(|error| StorageBackendError::backend("open table constraints", error))?,
        };
        if let Some(oids) = constraints.catalog_oids {
            if !oids.is_valid_for(
                uqa_sql::catalog::relation_oids::RelationOidKind::Table,
                &schema.object_id,
            ) {
                return Err(StorageBackendError::Other(format!(
                    "table `{table_name}` records invalid catalog OIDs"
                )));
            }
        }
        uqa_sql::schema::constraint_metadata::identity::validate_not_null_identities(&columns)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        uqa_sql::schema::constraint_metadata::identity::foreign_keys::validate(
            &columns,
            &constraints,
        )
        .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        Ok((columns, constraints))
    }

    pub(super) fn load_session_table(
        &self,
        catalog: &dyn CatalogFacade,
        backend: &Arc<dyn PersistentStorageBackend>,
        schema: TableSchema,
        security: crate::state::BoundTableSecurity,
        names: &KeyConstraintNames,
    ) -> StorageBackendResult<Arc<TableState>> {
        let table_name = schema.relation.qualified_name();
        let analyzer: Analyzer = serde_json::from_str(&schema.analyzer_json)?;
        let docs = backend.document_store(&table_name);
        let inv = self.open_text_index(Some(backend.as_ref()), &table_name, analyzer.clone())?;
        let mut vectors: BTreeMap<FieldName, Box<dyn VectorIndex>> = BTreeMap::new();
        for vector_field in &schema.vector_fields {
            vectors.insert(
                vector_field.field.clone(),
                backend.vector_index(
                    &table_name,
                    &vector_field.field,
                    vector_field.dimensions,
                    VectorIndexSpec::BruteForce,
                    VectorIndexOpenMode::Restore,
                )?,
            );
        }
        let (columns, constraints) = Self::decode_table_definition(&schema, Some(names))?;
        let column_stats =
            Self::load_column_stats_from_catalog(catalog, &table_name, schema.object_id)?;
        let column_stats_dirty = (column_stats.is_empty() && !columns.is_empty())
            || MaintenanceState::load_for(catalog, &table_name, schema.object_id)?
                .invalidates_existing_statistics();
        let max_id = docs.max_doc_id()?;
        let persisted_next_id = if columns.iter().any(|column| {
            column
                .auto_increment
                .as_ref()
                .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy)
        }) {
            Self::load_persisted_next_id(catalog, &table_name)?
        } else {
            None
        };
        let next_id = uqa_storage::document_store::identifiers::restored_document_id_watermark(
            max_id,
            persisted_next_id,
        );
        let maps_integer_keys = Self::restored_key_mapping(catalog, &columns, schema.object_id)?;
        let contents = crate::state::TableContents {
            object_id: schema.object_id,
            storage_generation: crate::state::TableGeneration::from_catalog(
                schema.storage_generation,
                catalog
                    .get_metadata(&crate::state::TableGeneration::key(schema.object_id))?
                    .as_deref(),
            )?,
            security: uqa_sql::catalog::table_metadata::TableMetadata::new(security),
            documents: docs.into(),
            text: inv.into(),
            vectors: vectors.into(),
            values: uqa_execution::catalog::index::value::ValueIndexes::default(),
            fts_fields: uqa_sql::catalog::table_metadata::TableMetadata::new(schema.fts_fields),
            columns: uqa_sql::catalog::table_definition::TableDefinition::new(&columns)
                .map_err(table_publication_error)?,
            constraints: uqa_sql::catalog::table_definition::NativeTableConstraints::new(
                constraints,
            )
            .map_err(table_publication_error)?,
            analyzer: uqa_analysis::AnalyzerDefinition::new(analyzer),
            next_id,
            heap_retirements: uqa_storage::mvcc::HeapRetirements::default(),
            tuple_versions: crate::state::TableTupleVersions::persistent(backend.clone()),
            maps_integer_keys,
            statistics: column_stats,
            statistics_loaded: true,
            statistics_dirty: column_stats_dirty,
            maintenance: MaintenanceState::default(),
        };
        Ok(Arc::new(contents.into_state(None)?))
    }
}
