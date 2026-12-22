//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind maintenance to retained table generations, session locks and provider transactions.
use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_core::DocId;
use uqa_execution::{
    maintenance::analyze::{
        admit_target, select_named_targets, AnalyzeCatalog, AnalyzeContext, AnalyzeNotices,
        AnalyzeTarget, SelectedAnalyzeTarget,
    },
    maintenance::{
        cluster, reindex, RelationMaintenance, VacuumContext, VacuumDocuments, VacuumRelations,
        VacuumStatistics, VacuumStorage, VacuumTable, VacuumTransactions, VacuumVectorIndexes,
    },
    mutation::publication::DocumentVectors,
};
use uqa_sql::{
    ast::RelationPersistence,
    catalog::resolution::{bound_relation_identity, RelationLookupMode},
    maintenance::{MaintenanceCommand, MaintenanceRequest, VacuumOptions, VacuumPrivileges},
    SQLError,
};
use uqa_storage::{document_store::Document, StorageBackendResult, StoredDocument};
impl Engine {
    pub(crate) fn analyze_execution_context(&self, check_privileges: bool) -> AnalyzeContext<'_> {
        AnalyzeContext {
            catalog: self,
            locks: self,
            notices: self,
            privileges: check_privileges.then_some(self),
        }
    }

    pub(crate) fn vacuum_execution_context(&self) -> VacuumContext<'_> {
        VacuumContext {
            relations: self,
            storage: self,
            maintenance: self,
            transactions: self,
        }
    }
}

impl TableState {
    fn maintenance_target(&self, name: String) -> AnalyzeTarget {
        AnalyzeTarget {
            name,
            object_id: self.object_id(),
            partitioned: self.hierarchy.read().partition_spec.is_some(),
        }
    }
}

impl AnalyzeCatalog for Engine {
    fn resolve(
        &self,
        name: &str,
        mode: RelationLookupMode,
    ) -> Result<Option<AnalyzeTarget>, SQLError> {
        let identity = match mode {
            RelationLookupMode::Dynamic => {
                let Some(name) = self.lookup_visible_table_reference(name)? else {
                    return Ok(None);
                };
                bound_relation_identity(&name)?
            }
            RelationLookupMode::Bound => {
                self.synchronize_table_catalog().map_err(|error| {
                    uqa_sql::catalog::errors::storage_error(
                        "refresh scheduled ANALYZE targets",
                        &error,
                    )
                })?;
                bound_relation_identity(name)?
            }
        };
        Ok(self
            .storage
            .tables
            .read()
            .get(&identity)
            .map(|table| table.maintenance_target(identity.qualified_name())))
    }

    fn all_tables(&self) -> Vec<AnalyzeTarget> {
        self.storage
            .tables
            .read()
            .iter()
            .map(|(name, table)| table.maintenance_target(name.qualified_name()))
            .collect()
    }

    fn current_target(&self, object_id: [u8; 16]) -> Option<AnalyzeTarget> {
        self.storage.tables.read().iter().find_map(|(name, table)| {
            (table.object_id() == object_id)
                .then(|| table.maintenance_target(name.qualified_name()))
        })
    }

    fn inheritance_parents(&self, relation: &uqa_core::RelationIdentity) -> Vec<String> {
        self.storage
            .tables
            .read()
            .get(relation)
            .map(|state| state.hierarchy.read().parents.clone())
            .unwrap_or_default()
    }

    fn descendants(&self, name: &str) -> Result<Vec<AnalyzeTarget>, SQLError> {
        let root =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        let tables = self.storage.tables.read();
        let mut targets = Vec::new();
        uqa_execution::catalog::hierarchy::visit_hierarchy_entries(
            &root,
            true,
            || tables.iter(),
            |table, parent| table.inherits_from(parent),
            &uqa_core::memory::ProductionControl::uncontrolled(),
            |identity| {
                let state = tables
                    .get(identity)
                    .ok_or_else(|| SQLError::UnknownTable(identity.qualified_name()))?;
                targets.push(state.maintenance_target(identity.qualified_name()));
                Ok(())
            },
        )?;
        Ok(targets)
    }
}

impl AnalyzeNotices for Engine {
    fn notice(&self, notice: uqa_sql::SQLNotice) {
        self.push_sql_notice(notice);
    }
}
impl VacuumPrivileges for Engine {
    fn permits_maintenance(
        &self,
        table: &str,
        command: MaintenanceCommand,
    ) -> Result<bool, SQLError> {
        self.table_maintenance_context()
            .permits_maintenance(table, command)
    }
}
struct VacuumTableBinding<'a> {
    engine: &'a Engine,
    table: Arc<TableState>,
}
struct SavedVacuumStatistics<'a> {
    engine: &'a Engine,
    table: &'a TableState,
    statistics: uqa_planner::ColumnStatistics,
    loaded: bool,
    dirty: bool,
}
impl VacuumStatistics for SavedVacuumStatistics<'_> {
    fn loaded(&self) -> bool {
        self.loaded
    }
    fn dirty(&self) -> bool {
        self.dirty
    }
    fn restore(&self) {
        *self.table.column_stats.write() = self.statistics.clone();
        *self.table.column_stats_loaded.write() = self.loaded;
        *self.table.column_stats_dirty.write() = self.dirty;
    }
    fn persist(&self, table: &str) -> StorageBackendResult<()> {
        if let Some(catalog) = self.engine.storage.catalog.as_ref() {
            Engine::persist_column_stats_rows(
                catalog.as_ref(),
                table,
                self.table.object_id(),
                &self.statistics,
            )?;
        }
        Ok(())
    }
}
impl VacuumRelations for Engine {
    fn require_table(&self, name: &str) -> Result<Box<dyn VacuumTable + '_>, SQLError> {
        Engine::require_table(self, name).map(|table| {
            Box::new(VacuumTableBinding {
                engine: self,
                table,
            }) as Box<dyn VacuumTable>
        })
    }
}
impl VacuumTable for VacuumTableBinding<'_> {
    fn statistics(&self) -> Box<dyn VacuumStatistics + '_> {
        let statistics = self.table.column_stats.read().clone();
        let loaded = *self.table.column_stats_loaded.read();
        let dirty = *self.table.column_stats_dirty.read();
        Box::new(SavedVacuumStatistics {
            engine: self.engine,
            table: &self.table,
            statistics,
            loaded,
            dirty,
        })
    }
    fn documents(&self) -> VacuumDocuments<'_> {
        Box::new(self.table.document_store.read())
    }
    fn document_vectors(&self, document: &Document) -> Result<DocumentVectors, SQLError> {
        Engine::document_vector_values(&self.table, document)
    }
    fn replace_heap(&self, name: &str) -> StorageBackendResult<()> {
        self.table.discard_document_count();
        self.table.document_store.write().clear()?;
        self.engine.replace_heap_generation(
            name,
            &self.table,
            crate::state::HeapReplacement::Rewrite,
        )
    }
    fn clear_text_index(&self) -> StorageBackendResult<()> {
        self.table.inverted_index.write().clear()
    }
    fn vector_indexes(&self) -> VacuumVectorIndexes<'_> {
        Box::new(self.table.vector_indexes.write())
    }
    fn clear_value_indexes(&self) -> StorageBackendResult<()> {
        self.table.value_indexes.write().clear()
    }
    fn persistence(&self) -> RelationPersistence {
        self.table.persistence
    }
    fn restore_document(
        &self,
        name: &str,
        id: DocId,
        document: StoredDocument,
        vectors: DocumentVectors,
    ) -> Result<(), SQLError> {
        // The rewrite retains the logical row and its version. Value indexes are absent until the replacement heap is complete.
        self.engine.validate_vector_values(name, &vectors)?;
        let text = self
            .engine
            .prepared_document_text_fields(name, document.fields())?;
        self.engine
            .publish_prepared_document_text(name, &self.table, id, text, true)?;
        let (fields, metadata) = document.into_parts();
        let location = self.engine.allocate_tuple_location(name, &self.table)?;
        let stored = StoredDocument::with_metadata(fields, metadata.with_tuple_location(location));
        self.engine.put_document_version(
            &self.table,
            self.table.document_store.write().as_mut(),
            id,
            stored,
            None,
        )?;
        self.engine.publish_document_vectors(name, id, vectors)?;
        self.engine.note_row_changed(name, id)
    }
    fn rebuild_indexes(
        &self,
        name: &str,
        rebuilt: &mut dyn FnMut() -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        self.engine
            .rebuild_rewritten_indexes(name, &self.table, rebuilt)
    }
    fn publish_rewrite(&self, name: &str, rows: u64) -> StorageBackendResult<()> {
        self.table.discard_document_count();
        self.engine
            .record_rewritten_statistics(name, &self.table, rows)?;
        self.engine.note_table_data_changed();
        Ok(())
    }
}
impl VacuumStorage for Engine {
    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        self.finish_reclamation(uqa_storage::StorageReclamation::Database)
    }

    fn finish_reclamation(
        &self,
        scope: uqa_storage::StorageReclamation,
    ) -> StorageBackendResult<()> {
        if let Some(backend) = self.storage.backend.as_ref() {
            backend.finish_reclamation(scope)?;
        }
        Ok(())
    }

    fn vacuum(&self) -> StorageBackendResult<()> {
        if let Some(backend) = self.storage.backend.as_ref() {
            backend.vacuum()?;
        }
        Ok(())
    }
    fn clear_btree_indexes(&self, table: &str) -> StorageBackendResult<()> {
        if let Some(backend) = self.storage.backend.as_ref() {
            backend.clear_btree_indexes(table)?;
        }
        Ok(())
    }
}
impl RelationMaintenance for Engine {
    fn reindex_target(
        &self,
        command: &uqa_sql::ast::ReindexStmt,
        selected: Option<reindex::Selection>,
    ) -> StorageBackendResult<Vec<reindex::Selection>> {
        use uqa_execution::schema::indexes::concurrent::{ConcurrentBuild, PendingIndex};
        let in_block = self.transaction_depth() != 0;
        let (targets, build) = self.with_storage_maintenance_scope(|_| {
            let registry = self.index_registry_context();
            let analyze = self.analyze_execution_context(false);
            let plan = reindex::prepare(&registry, &analyze, command, selected, in_block).map_err(
                |error| {
                    uqa_execution::storage_errors::catalog_read_error(
                        "select REINDEX target",
                        error,
                    )
                },
            )?;
            match plan {
                reindex::Plan::Batch(targets) => Ok((targets, None)),
                reindex::Plan::Rebuild { rows, mode } => {
                    if rows.is_empty() {
                        return Ok((Vec::new(), None));
                    }
                    self.prepare_storage_maintenance_writer()?;
                    let creation = self.index_creation_context();
                    if mode.concurrent() {
                        let report = reindex::ConcurrentReport::begin(command, &rows)?;
                        let pending = PendingIndex::replacements(&registry, &creation, &rows)?;
                        return Ok((
                            Vec::new(),
                            Some((ConcurrentBuild::new(self, pending)?, report)),
                        ));
                    }
                    reindex::rebuild(&registry, &creation, &rows, command)?;
                    Ok((Vec::new(), None))
                }
            }
        })?;
        if let Some((build, report)) = build {
            self.finish_concurrent_build(build)?;
            if let Some(report) = report {
                report.complete(self.index_creation_context().notices);
            }
        }
        Ok(targets)
    }
    fn cluster_target(
        &self,
        task: cluster::Task,
        verbose: bool,
    ) -> StorageBackendResult<Vec<cluster::Selection>> {
        let in_block = self.transaction_depth() != 0;
        self.with_storage_maintenance_scope(|engine| {
            let context = engine.index_registry_context();
            let plan = cluster::prepare(
                &context,
                &engine.analyze_execution_context(true),
                &engine.table_maintenance_context().authorization,
                task,
                in_block,
            )
            .map_err(|error| {
                uqa_execution::storage_errors::catalog_read_error("select CLUSTER target", error)
            })?;
            match plan {
                cluster::Plan::Batch(tasks) => Ok(tasks),
                cluster::Plan::Rewrite(index) => {
                    engine.cluster_heap(&index, verbose)?;
                    Ok(Vec::new())
                }
            }
        })
    }
    fn vacuum_target(
        &self,
        target: &SelectedAnalyzeTarget,
        options: &VacuumOptions,
    ) -> StorageBackendResult<bool> {
        use crate::row_locks::RelationLockMode;
        let mode = if options.full() {
            RelationLockMode::AccessExclusive
        } else {
            RelationLockMode::ShareUpdateExclusive
        };
        self.with_storage_maintenance_scope(|engine| {
            let selected = admit_target(
                &engine.analyze_execution_context(true),
                target.clone(),
                options.request(),
                mode,
            )
            .map_err(|error| uqa_storage::StorageBackendError::backend("VACUUM locking", error))?;
            let Some(table) = selected else {
                return Ok(false);
            };
            if !table.partitioned {
                engine.vacuum_heap(&table.name, options)?;
            }
            Ok(true)
        })
    }

    fn select_targets(
        &self,
        name: Option<&str>,
        descendants: bool,
        request: MaintenanceRequest,
    ) -> Result<Vec<SelectedAnalyzeTarget>, SQLError> {
        if let Some(name) = name {
            return self
                .with_storage_maintenance_scope(|engine| {
                    select_named_targets(
                        &engine.analyze_execution_context(true),
                        name,
                        descendants,
                        request,
                    )
                    .map_err(|error| {
                        uqa_storage::StorageBackendError::backend(
                            "select maintenance targets",
                            error,
                        )
                    })
                })
                .map_err(|error| {
                    uqa_sql::catalog::errors::storage_error("select maintenance targets", &error)
                });
        }
        self.synchronize_table_catalog().map_err(|error| {
            uqa_execution::storage_errors::storage_error("select maintenance tables", &error)
        })?;
        Ok(AnalyzeCatalog::all_tables(self)
            .into_iter()
            .map(SelectedAnalyzeTarget::Discovered)
            .collect())
    }
    fn analyze_target(
        &self,
        table: SelectedAnalyzeTarget,
        columns: &[String],
        request: MaintenanceRequest,
    ) -> StorageBackendResult<()> {
        self.run_analyze_target(table, columns, request)
    }
}
impl VacuumTransactions for Engine {
    fn depth(&self) -> usize {
        self.transaction_depth()
    }
}
