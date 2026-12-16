//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Analyzer, FDW, view, index, path-index, and FTS registry restoration.

use super::{BTreeMap, CatalogFacade, Engine, StorageBackendError, StorageBackendResult};

impl Engine {
    /// Rehydrate analyzer, foreign-data, catalog-index, and path-index
    /// registries from the catalog. Apply registration side effects without
    /// writing them back, so loading remains idempotent.
    pub(super) fn restore_engine_registries_from_catalog(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        self.restore_sequences_from_catalog(catalog, mode.allows_migration())?;
        self.restore_registries_after_sequences(catalog, mode)
    }

    pub(super) fn restore_registries_after_sequences(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        *self.durable.graph_catalog_oids.write() =
            uqa_execution::catalog::graph_oids::load(catalog)?;
        self.restore_registries_after_graph_oids(catalog, mode)
    }

    pub(super) fn restore_registries_after_graph_oids(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        self.restore_enums_from_catalog(catalog)?;
        self.restore_shells_from_catalog(catalog)?;
        self.restore_registries_after_shells(catalog, mode)
    }

    pub(super) fn restore_registries_after_shells(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        self.restore_ranges_from_catalog(catalog)?;
        let comments =
            uqa_execution::catalog::comments::restore(catalog, &self.durable.comments.read())?;
        *self.durable.comments.write() = comments;
        self.restore_composites_from_catalog(catalog)?;
        self.restore_registries_after_composites(catalog, mode)
    }

    pub(super) fn restore_registries_after_composites(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        let domains = self.restore_domains_from_catalog(catalog, mode.allows_migration())?;
        self.restore_registries_after_domains(catalog, mode, domains)
    }

    pub(super) fn restore_registries_after_domains(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
        domains: uqa_execution::catalog::domain::DomainRestoreState,
    ) -> StorageBackendResult<()> {
        *self.durable.system_relation_security.write() =
            uqa_execution::catalog::security::system_relations::restore(
                catalog,
                &self.durable.roles.read(),
                mode.allows_migration(),
            )?;
        self.restore_database_security_from_metadata(catalog, mode.allows_migration())?;
        let defaults = uqa_execution::catalog::security::default_acl::persistence::restore(
            catalog,
            &self.durable.roles.read(),
            self.durable.default_acls.read().budget(),
        )?;
        self.durable.default_acls.write().replace_durable(defaults);
        let settings = uqa_execution::catalog::security::role_settings::persistence::restore(
            catalog,
            &self.durable.roles.read(),
            self.durable.role_settings.read().budget(),
        )?;
        self.durable.role_settings.write().replace_durable(settings);
        let grants = uqa_execution::catalog::security::parameters::restore(
            catalog,
            &self.durable.roles.read(),
            self.durable.parameter_grants.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .parameter_grants
            .write()
            .replace_durable(grants);
        let labels = uqa_execution::catalog::security_labels::restore(
            catalog,
            self.durable.security_labels.read().budget(),
        )?;
        self.durable.security_labels.write().replace_durable(labels);
        let index_support = uqa_execution::catalog::index_support::persistence::restore(
            catalog,
            self.durable.index_support.read().budget(),
        )?;
        self.durable
            .index_support
            .write()
            .replace_durable(index_support);
        let operators = uqa_execution::catalog::operators::persistence::restore(
            catalog,
            self.durable.operators.read().budget(),
        )?;
        self.durable.operators.write().replace_durable(operators);
        let casts = uqa_execution::catalog::casts::persistence::restore(
            catalog,
            self.durable.casts.read().budget(),
        )?;
        self.durable.casts.write().replace_durable(casts);
        let transforms = uqa_execution::catalog::transforms::persistence::restore(
            catalog,
            self.durable.transforms.read().budget(),
        )?;
        self.durable.transforms.write().replace_durable(transforms);
        let event_triggers = uqa_execution::catalog::event_triggers::persistence::restore(
            catalog,
            self.durable.event_triggers.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .event_triggers
            .write()
            .replace_durable(event_triggers);
        let statistics_objects = uqa_execution::catalog::statistics::persistence::restore(
            catalog,
            self.durable.statistics_objects.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .statistics_objects
            .write()
            .replace_durable(statistics_objects);
        self.restore_replication_catalogs(catalog)?;
        let configurations = uqa_execution::catalog::text_search::persistence::restore(
            catalog,
            self.durable.text_search_definitions.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.install_restored_text_search_definitions(configurations)?;
        self.restore_collation_definitions(catalog)?;
        let objects = uqa_execution::catalog::large_objects::restore(
            catalog,
            &self.durable.roles.read(),
            self.durable.large_objects.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable.large_objects.write().replace_durable(objects);
        // Install definition-only routine placeholders before any stored expression is rebound. Final compilation waits until every row-producing relation registry is present, which also permits views and routines to bind each other without recursive catalog synchronization.
        let pending_sql_functions =
            self.install_sql_function_restore_placeholders(catalog, mode)?;
        *self.durable.builtin_routine_security.write() =
            uqa_execution::catalog::security::builtin_routines::restore(
                catalog,
                &self.durable.roles.read(),
            )?;
        self.restore_registries_after_builtin_authority(
            catalog,
            mode,
            domains,
            pending_sql_functions,
        )
    }

    pub(super) fn restore_registries_after_builtin_authority(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
        domains: uqa_execution::catalog::domain::DomainRestoreState,
        pending_sql_functions: Option<
            uqa_execution::routines::restoration::PendingSQLFunctionRestore,
        >,
    ) -> StorageBackendResult<()> {
        self.restore_schema_routine_identities(mode)?;
        self.restore_analyzers_from_catalog(catalog, mode)?;
        self.restore_registries_before_path_indexes(catalog, mode, domains, pending_sql_functions)?;
        self.restore_path_indexes(None)
    }

    pub(super) fn restore_registries_before_path_indexes(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
        domains: uqa_execution::catalog::domain::DomainRestoreState,
        pending_sql_functions: Option<
            uqa_execution::routines::restoration::PendingSQLFunctionRestore,
        >,
    ) -> StorageBackendResult<()> {
        self.restore_relations_before_routine_bodies(catalog, mode)?;
        if let Some(pending) = pending_sql_functions {
            self.finalize_sql_function_restore(pending, mode)?;
        }
        self.restore_registries_after_routine_bodies(catalog, mode, domains)
    }

    pub(super) fn restore_relations_before_routine_bodies(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        self.restore_foreign_registries_from_catalog(catalog, mode)?;
        // Legacy unqualified view sources can refer to foreign tables.
        self.restore_views_from_catalog(catalog, mode)
    }

    pub(super) fn restore_registries_after_routine_bodies(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
        domains: uqa_execution::catalog::domain::DomainRestoreState,
    ) -> StorageBackendResult<()> {
        // Triggers and rules may target views, so both event registries must be
        // restored only after the complete relation namespace is available.
        self.event_restore_context()
            .restore_triggers_from_metadata(catalog, mode.allows_migration())?;
        self.event_restore_context()
            .restore_rules_from_metadata(catalog, mode.allows_migration())?;
        self.restore_catalog_indexes_from_catalog(catalog, mode)?;
        self.finish_domain_restoration(catalog, domains)?;
        uqa_execution::catalog::domain::restore_constructors(
            &self.schema_dependency_binding_context(),
            self,
            mode.allows_migration(),
        )
        .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        let restored = self.restored_catalog_read_view();
        uqa_execution::catalog::range_type::validate_catalog(&restored)
            .and_then(|()| {
                uqa_execution::catalog::image_validation::validate_type_support(
                    &restored,
                    restored.snapshot().definitions.transforms.budget(),
                    &self.runtime.cancellation,
                )
            })
            .and_then(|()| {
                uqa_execution::catalog::image_validation::validate_statistics_objects(
                    &restored,
                    restored.snapshot().definitions.statistics_objects.budget(),
                    &self.runtime.cancellation,
                )
            })
            .and_then(|()| {
                uqa_execution::catalog::image_validation::validate_database_event_triggers(
                    &restored,
                    restored.snapshot().definitions.event_triggers.budget(),
                    &self.runtime.cancellation,
                )
            })
            .and_then(|()| {
                uqa_execution::catalog::image_validation::validate_extensions(
                    &restored,
                    restored
                        .snapshot()
                        .definitions
                        .installed_extensions
                        .budget(),
                    &self.runtime.cancellation,
                )
            })
            .and_then(|()| {
                uqa_execution::catalog::image_validation::validate_logical_replication(
                    &restored,
                    restored.snapshot().definitions.publications.budget(),
                    &self.runtime.cancellation,
                )
            })
            .map_err(|error| StorageBackendError::Other(error.to_string()))
    }

    pub(super) fn install_restored_text_search_definitions(
        &self,
        definitions: uqa_sql::catalog::text_search::definitions::TextSearchDefinitions,
    ) -> StorageBackendResult<()> {
        if !definitions.is_empty() {
            self.validate_restored_declarations(
                &definitions,
                definitions.budget(),
                uqa_execution::catalog::image_validation::validate_text_search_definitions,
            )?;
        }
        self.durable
            .text_search_definitions
            .write()
            .replace_durable(definitions);
        Ok(())
    }

    fn restore_collation_definitions(
        &self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        let definitions = uqa_execution::catalog::collations::restore(
            catalog,
            self.durable.collation_definitions.read().budget(),
            &self.runtime.cancellation,
        )?;
        if !definitions.is_empty() {
            self.validate_restored_declarations(
                &definitions,
                definitions.budget(),
                uqa_execution::catalog::image_validation::validate_collation_definitions,
            )?;
        }
        self.durable
            .collation_definitions
            .write()
            .replace_durable(definitions);
        Ok(())
    }

    fn validate_restored_declarations<T>(
        &self,
        definitions: &T,
        memory: &uqa_core::memory::MemoryBudget,
        validate: impl FnOnce(
            &uqa_execution::catalog::CatalogReadView,
            &T,
            &uqa_core::memory::MemoryBudget,
            &uqa_core::CancellationToken,
        ) -> Result<(), uqa_sql::SQLError>,
    ) -> StorageBackendResult<()> {
        let cancellation = &self.runtime.cancellation;
        let control = uqa_core::memory::ProductionControl::new(memory, cancellation, cancellation);
        self.restored_catalog_read_view_with_control(&control)
            .and_then(|view| validate(&view, definitions, memory, cancellation))
            .map_err(|error| StorageBackendError::Other(error.to_string()))
    }

    fn restore_replication_catalogs(
        &self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        let publications = uqa_execution::catalog::publications::persistence::restore(
            catalog,
            self.durable.publications.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .publications
            .write()
            .replace_durable(publications);
        let subscriptions = uqa_execution::catalog::subscriptions::persistence::restore(
            catalog,
            self.durable.subscriptions.read().budget(),
            &self.runtime.cancellation,
        )?;
        self.durable
            .subscriptions
            .write()
            .replace_durable(subscriptions);
        let replication_origins =
            uqa_execution::catalog::replication_origins::persistence::restore(
                catalog,
                self.durable.replication_origins.read().budget(),
                &self.runtime.cancellation,
            )?;
        self.durable
            .replication_origins
            .write()
            .replace_durable(replication_origins);
        Ok(())
    }

    fn restore_foreign_registries_from_catalog(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        let restored = uqa_execution::catalog::foreign::restoration::restore(
            &uqa_execution::catalog::foreign::restoration::ForeignRestoreContext {
                registry: self,
                publication: self,
                routines: self,
                schema: self.foreign_schema_context(),
                sequences: self.sequence_owner_publication_context(),
                roles: self,
                cancellation: &self.runtime.cancellation,
            },
            catalog,
            mode.allows_migration(),
        )?;
        *self.durable.foreign_wrappers.write() = restored.wrappers;
        *self.durable.foreign_servers.write() = restored.servers;
        *self.durable.user_mappings.write() = restored.user_mappings;
        *self.durable.foreign_catalog.write() = restored.relations;
        Ok(())
    }

    fn restore_catalog_indexes_from_catalog(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        let mut resolution = self.session_execution_view().relation_name_resolution();
        resolution.set_lookup_mode(crate::capabilities::RelationLookupMode::Bound);
        let mut rows = uqa_execution::schema::indexes::restoration::restore(
            catalog,
            &self.catalog_read_view(),
            &resolution,
            mode.allows_migration(),
        )?;
        for (relation, columns, constraints) in std::mem::take(&mut rows.schemas) {
            let state = uqa_execution::schema::publication::TableSchemaCatalog::table_state(
                self,
                &relation.qualified_name(),
            )?
            .ok_or_else(|| StorageBackendError::Other("restored index owner disappeared".into()))?;
            state.publish_constraints(columns, constraints)?;
        }
        uqa_execution::schema::indexes::restoration::restore_constructors(
            catalog,
            &self.schema_dependency_binding_context(),
            &mut rows,
            mode.allows_migration(),
        )?;
        uqa_execution::schema::indexes::registry::build_restored_partition_indexes(
            &self.index_registry_context(),
            &rows.builds,
        )?;
        *self.durable.catalog_indexes.write() = rows.catalog().clone();
        for row in rows.iter() {
            let keys = uqa_sql::ast::IndexKey::read_stored_uncontrolled(&row.columns_json)
                .map_err(|error| StorageBackendError::backend("open index columns", error))?;
            let columns = keys
                .iter()
                .filter_map(uqa_sql::ast::IndexKey::column)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let parameters: BTreeMap<String, String> = serde_json::from_str(&row.parameters_json)?;
            if row.index_type.eq_ignore_ascii_case("gin") {
                let analyzer = parameters
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("analyzer"))
                    .map(|(_, v)| v.as_str());
                for col in &columns {
                    self.restore_fts_field_from_catalog(&row.table_name, col, analyzer)
                        .map_err(StorageBackendError::Other)?;
                }
            } else if uqa_execution::catalog::index::vectors::is_vector_method(&row.index_type) {
                for col in &columns {
                    let Some(
                        uqa_sql::ast::ColumnType::Vector(dim)
                        | uqa_sql::ast::ColumnType::Tensor(dim),
                    ) = self.column_type(&row.table_name, col)?
                    else {
                        return Err(StorageBackendError::Other(format!(
                            "vector index `{}` references missing or non-vector column `{}`.`{col}`",
                            row.relation.qualified_name(),
                            row.table_name
                        )));
                    };
                    let spec = uqa_execution::catalog::index::vectors::stored_spec(row, dim)?;
                    if !self.restore_vector_field_index(&row.table_name, col, dim, spec)? {
                        return Err(StorageBackendError::Other(format!(
                            "failed to restore vector index `{}` for table `{}`",
                            row.relation.qualified_name(),
                            row.table_name
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Rebuild FTS postings after catalog initialization replaces an incompatible legacy storage shape, inside the initial restore transaction. Runtime registry reloads must not consult this marker, because rebuilding would turn reads and rollback cleanup into writes.
    pub(super) fn repair_reset_fts_storage(
        &self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        if !catalog.fts_storage_was_reset() {
            return Ok(());
        }
        let tables = self
            .durable
            .catalog_indexes
            .read()
            .values()
            .filter(|row| row.index_type.eq_ignore_ascii_case("gin"))
            .map(|row| row.table_name.clone())
            .collect::<std::collections::BTreeSet<_>>();
        for table_name in tables {
            let table = self.try_table(&table_name)?.ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "GIN catalog repair references missing table `{table_name}`"
                ))
            })?;
            Self::rebuild_fts_index(&table)?;
        }
        Ok(())
    }

    pub(super) fn restore_path_indexes(
        &self,
        changed: Option<&std::collections::BTreeSet<String>>,
    ) -> StorageBackendResult<()> {
        if changed.is_some_and(std::collections::BTreeSet::is_empty) {
            return Ok(());
        }
        let graphs = self.durable.graphs.read().clone();
        let current = self.durable.path_indexes.read().clone();
        let indexes = current.restored(
            &graphs,
            self.storage.catalog.as_ref().expect("persistent catalog"),
            self.storage.backend.as_ref().expect("persistent backend"),
            changed,
        )?;
        *self.durable.path_indexes.write() = indexes;
        Ok(())
    }
}

impl Engine {
    /// Registry loading and ordinary opening share the same model-cache semantics.
    pub(super) fn restore_model_caches(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
    ) -> StorageBackendResult<()> {
        self.restore_models_from_catalog(catalog)?;
        for (name, json) in catalog.load_all_scoring_params()? {
            self.durable.scoring_params.write().insert(name, json)?;
        }
        Ok(())
    }

    pub(super) fn restore_models_from_catalog(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
    ) -> StorageBackendResult<()> {
        for (name, json) in catalog.load_models()? {
            let model = super::Arc::new(serde_json::from_str::<super::DeepModel>(&json)?);
            self.durable.models.write().insert(name, model)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
