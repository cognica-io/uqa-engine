//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Metadata and publication adapters for SQL-owned index declarations and execution-owned builds.
use crate::{capabilities::RelationResolution, Engine};
use uqa_core::memory::RetainedValue;
use uqa_execution::row_locks::RelationLockMode;
use uqa_execution::schema::indexes::concurrent::{
    self, ConcurrentBuild, Participants, PendingIndex, Transactions,
};
use uqa_execution::schema::indexes::progress::IndexBuildProgress;
use uqa_execution::schema::indexes::registry::binding;
use uqa_execution::schema::indexes::registry::{
    IndexPublicationKind, IndexRegistryContext, IndexRegistryPublication,
};
use uqa_execution::schema::indexes::renaming::{
    IndexRenameContext, IndexRenameTransactions, IndexRenameWrite,
};
use uqa_execution::schema::indexes::{
    creation::{
        self, IndexBuildCommand, IndexCreationContext, IndexCreationNamespace,
        IndexCreationPublication,
    },
    IndexBuildContext,
};
use uqa_execution::storage_errors::{catalog_read_error, storage_error};
use uqa_sql::ast::CreateIndex;
use uqa_sql::catalog::backend_progress::create_index::Command;
use uqa_sql::schema::indexes::options::IndexBuilder;
use uqa_sql::{
    ast::ColumnType, catalog::index::IndexDefinition, schema::indexes::vectors::VectorIndexCatalog,
    SQLError,
};
use uqa_storage::vector_index::VectorIndexSpec;
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};
impl Engine {
    pub(crate) fn index_registry_context(&self) -> IndexRegistryContext<'_> {
        IndexRegistryContext {
            hierarchy: self,
            command: None,
            identities: self.catalog_identity_reservation_context(),
            constraint_catalog: self,
            publication: self,
            builds: self,
            retirement: self,
            vectors: self,
            tables: self,
            locks: self,
            lock_catalog: self,
        }
    }
    pub(crate) fn index_creation_context(&self) -> IndexCreationContext<'_> {
        let runtime = self.query_runtime_view();
        IndexCreationContext {
            creation: self.relation_creation_context(),
            namespace: self,
            names: self,
            schema: self,
            bindings: self,
            unique: IndexBuildContext {
                cancellation: runtime.cancellation.clone(),
                catalog: self,
                reads: self,
                expressions: self.constraint_execution_context().index_expressions(),
                memory: runtime.settings,
                description: self,
            },
            vectors: self,
            publication: self,
            notices: runtime.notices,
        }
    }
}

impl IndexRegistryPublication for Engine {
    fn index_catalog(
        &self,
    ) -> RetainedValue<uqa_execution::catalog::index::registry::CatalogIndexes> {
        self.durable.catalog_indexes.snapshot()
    }

    fn index_table_persistence(
        &self,
        name: &str,
    ) -> StorageBackendResult<uqa_sql::ast::RelationPersistence> {
        let relation = uqa_core::RelationIdentity::from_legacy_name(name)
            .map_err(StorageBackendError::Other)?;
        self.storage
            .tables
            .read()
            .get(&relation)
            .map(|table| table.persistence)
            .ok_or_else(|| StorageBackendError::Other(format!("index table `{name}` disappeared")))
    }

    fn persist_index(
        &self,
        row: &CatalogIndexRow,
        kind: IndexPublicationKind,
    ) -> StorageBackendResult<()> {
        let relation = uqa_core::RelationIdentity::from_legacy_name(&row.table_name)
            .map_err(StorageBackendError::Other)?;
        let table = self
            .storage
            .tables
            .read()
            .get(&relation)
            .cloned()
            .ok_or_else(|| {
                StorageBackendError::Other(format!("index table `{}` disappeared", row.table_name))
            })?;
        self.session.record_catalog_tuple_write();
        if table.persistence != uqa_sql::ast::RelationPersistence::Temporary {
            if let Some(catalog) = &self.storage.catalog {
                catalog.save_catalog_index_row(row)?;
                // Renames and partition attachments can change pg_constraint
                // while retaining the owning table's declaration and data.
                if let Some(constraint) = uqa_execution::catalog::index::index_definition(row)?
                    .relationships
                    .owning_constraint
                {
                    uqa_execution::catalog::tuples::publication::queue_owned_index(
                        catalog.as_ref(),
                        &relation,
                        table.object_id(),
                        constraint,
                    )?;
                }
                self.note_table_catalog_changed();
            }
        }
        if kind == IndexPublicationKind::Definition {
            self.note_prepared_table_change(&table);
        }
        Ok(())
    }

    fn erase_index(
        &self,
        row: &CatalogIndexRow,
        kind: IndexPublicationKind,
    ) -> StorageBackendResult<()> {
        let relation = uqa_core::RelationIdentity::from_legacy_name(&row.table_name)
            .map_err(StorageBackendError::Other)?;
        let table = self.storage.tables.read().get(&relation).cloned();
        let temporary = table
            .as_ref()
            .is_some_and(|table| table.persistence == uqa_sql::ast::RelationPersistence::Temporary);
        self.session.record_catalog_tuple_write();
        if !temporary {
            if let Some(catalog) = &self.storage.catalog {
                catalog.drop_catalog_index(&row.relation)?;
                self.note_table_catalog_changed();
            }
        }
        if kind == IndexPublicationKind::Definition {
            if let Some(table) = &table {
                if let Some(binding) = uqa_execution::catalog::index::index_definition(row)?.catalog
                {
                    let previous = table.column_stats.read().clone();
                    if previous
                        .index_statistics_for(&binding.identity.object_id)
                        .is_some()
                    {
                        let reads = self.query_retention_control().map_err(|error| {
                            StorageBackendError::backend("index statistics resources", error)
                        })?;
                        let stats = previous
                            .without_index(&binding.identity.object_id, reads.production_control())
                            .map_err(|error| {
                                StorageBackendError::backend("retire index statistics", error)
                            })?;
                        if let Some(catalog) =
                            self.storage.catalog.as_deref().filter(|_| !temporary)
                        {
                            Self::persist_statistics_extensions(
                                catalog,
                                &row.table_name,
                                table.object_id(),
                                &stats,
                            )?;
                        }
                        *table.column_stats.write() = stats;
                    }
                }
            }
            self.note_prepared_relation_change(&relation);
        }
        Ok(())
    }

    fn publish_indexes(&self, indexes: uqa_execution::catalog::index::registry::CatalogIndexes) {
        *self.durable.catalog_indexes.write() = indexes;
        self.note_catalog_registry_changed();
    }

    fn rebind_diskann_index(&self, row: &CatalogIndexRow) -> StorageBackendResult<()> {
        let (field, dimensions, parameters) =
            uqa_execution::schema::indexes::diskann::target(self, row)?;
        let index = self.build_catalog_diskann_index(
            row,
            &field,
            dimensions,
            parameters,
            uqa_storage::VectorIndexOpenMode::Restore,
        )?;
        let relation = uqa_core::RelationIdentity::from_legacy_name(&row.table_name)
            .map_err(StorageBackendError::Other)?;
        let table = self
            .storage
            .tables
            .read()
            .get(&relation)
            .cloned()
            .ok_or_else(|| StorageBackendError::Other("renamed index table disappeared".into()))?;
        table
            .vector_indexes
            .write()
            .live_mut()?
            .insert(field, index)?;
        Ok(())
    }

    fn publish_index_measurements(
        &self,
        indexes: &[uqa_execution::schema::indexes::registry::BuiltIndex<'_>],
    ) -> StorageBackendResult<()> {
        self.record_built_index_statistics(indexes)
    }

    fn refresh_index_table(&self, table: &str) -> StorageBackendResult<()> {
        self.refresh_value_indexes_for_table(table)
    }

    fn rebuild_index(
        &self,
        index: &CatalogIndexRow,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
        command: IndexBuildCommand<'_>,
    ) -> StorageBackendResult<()> {
        self.rebuild_index_values(index, binding, command)
    }

    fn refresh_index_build(
        &self,
        index: &CatalogIndexRow,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
        command: IndexBuildCommand<'_>,
    ) -> StorageBackendResult<()> {
        let table = &index.table_name;
        self.install_checked_index(index, binding, command)?;
        self.refresh_value_indexes_for_build(
            table,
            command.progress.map(|progress| (binding, progress)),
        )
    }

    fn rebind_persistent_vector_field(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<()> {
        let relation = uqa_core::RelationIdentity::from_legacy_name(table)
            .map_err(StorageBackendError::Other)?;
        let state = self
            .storage
            .tables
            .read()
            .get(&relation)
            .cloned()
            .ok_or_else(|| {
                StorageBackendError::Other(format!("published index table `{table}` disappeared"))
            })?;
        if self.storage.backend.is_some()
            && state.persistence != uqa_sql::ast::RelationPersistence::Temporary
        {
            if state.vector_indexes.read().get(field).is_some_and(|index| {
                index.dimensions() == dimensions && index.physical_configuration() == Some(spec)
            }) {
                return Ok(());
            }
            let index = self.build_vector_index_for_restore(table, field, dimensions, spec)?;
            state
                .vector_indexes
                .write()
                .live_mut()?
                .insert(field.into(), index)?;
        }
        Ok(())
    }
}

impl IndexRenameTransactions for Engine {
    fn with_index_rename(
        &self,
        write: IndexRenameWrite<'_>,
    ) -> Result<uqa_sql::SQLResult, SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            write(&IndexRenameContext {
                registry: engine.index_registry_context(),
                constraints: engine.constraint_alter_context(),
                binding: engine.table_alter_binding_context(),
            })
        })
    }
}
impl IndexCreationNamespace for Engine {
    fn ensure_table_owner(&self, table: &str) -> Result<(), SQLError> {
        Engine::ensure_table_owner(self, table).map(|_| ())
    }

    fn relation_exists(&self, name: &str) -> Result<bool, SQLError> {
        Ok(matches!(
            self.resolve_bound_relation_kind(name)?,
            RelationResolution::Found(_, _)
        ))
    }
}
impl VectorIndexCatalog for Engine {
    fn resolve_table_name(&self, name: &str) -> Result<Option<String>, SQLError> {
        self.try_resolve_table_name(name)
            .map_err(|error| storage_error("CREATE INDEX", &error))
    }
    fn column_type(&self, table: &str, column: &str) -> Result<Option<ColumnType>, SQLError> {
        Engine::column_type(self, table, column)
            .map_err(|error| storage_error("CREATE INDEX", &error))
    }
    fn vector_index_names(&self, table: &str, column: &str) -> Result<Vec<String>, SQLError> {
        self.vector_catalog_index_names_for_column(table, column)
            .map_err(|error| storage_error("CREATE INDEX", &error))
    }
}
impl IndexCreationPublication for Engine {
    fn create_concurrent_index(
        &self,
        statement: uqa_sql::ast::CreateIndex,
    ) -> Result<(), SQLError> {
        self.build_concurrent_index(statement)
    }

    fn index_owner_scope(
        &self,
        table: &str,
    ) -> Result<
        Box<dyn uqa_execution::routines::configuration::RoutineConfigurationGuard + '_>,
        SQLError,
    > {
        let table = self.require_table(table)?;
        Ok(Box::new(self.index_owner_guard(&table)?))
    }

    fn begin_index_build(
        &self,
        table: &str,
        builder: IndexBuilder,
        command: uqa_sql::catalog::backend_progress::create_index::Command,
        index: Option<i64>,
    ) -> Result<Option<Box<dyn IndexBuildProgress + '_>>, SQLError> {
        self.begin_index_command(table, builder.method(), command, index)
    }

    fn publish_create_index(
        &self,
        relation: &uqa_core::RelationIdentity,
        definition: &IndexDefinition,
        command: IndexBuildCommand<'_>,
    ) -> Result<(), SQLError> {
        self.publish_index_build(
            &crate::catalog_indexes::IndexRegistration {
                name: &relation.qualified_name(),
                index_type: command.builder.method().name,
                table: &command.statement.table,
                columns: &command.statement.columns,
                options: &command.statement.options,
                definition,
            },
            definition.state.ready().then_some(command),
        )
        .map_err(|error| storage_error("CREATE INDEX", &error))
    }

    fn create_diskann_field(
        &self,
        row: &CatalogIndexRow,
        field: &str,
        dimensions: u32,
        parameters: uqa_storage::vector_index::DiskANNIndexParams,
    ) -> Result<(), SQLError> {
        self.prepare_explicit_transaction_writer()?;
        self.install_catalog_diskann_index(row, field, dimensions, parameters)
            .map_err(|error| storage_error("CREATE INDEX diskann", &error))
    }
    fn add_text_field(
        &self,
        table: &str,
        column: &str,
        analyzer: Option<&str>,
    ) -> Result<(), SQLError> {
        self.build_text_field(table, column, analyzer, None)
    }

    fn build_text_field(
        &self,
        table: &str,
        column: &str,
        analyzer: Option<&str>,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> Result<(), SQLError> {
        // Admit a deferred statement writer before changing physical storage. Initial restoration already owns its backend transaction and has no session frame to promote.
        self.prepare_explicit_transaction_writer()?;
        self.add_fts_field_with_analyzer_inner(table, column.to_string(), analyzer, progress)
    }
    fn rebuild_vector_field(
        &self,
        table: &str,
        column: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> Result<bool, SQLError> {
        self.prepare_explicit_transaction_writer()?;
        self.rebuild_vector_field_in_transaction(table, column, dimensions, spec)
            .map_err(|error| storage_error("CREATE INDEX vector field", &error))
    }
}

fn failure(error: SQLError) -> StorageBackendError {
    catalog_read_error("concurrent index build", error)
}

impl Engine {
    fn build_concurrent_index(&self, mut statement: CreateIndex) -> Result<(), SQLError> {
        if self.transaction_depth() != 0 {
            return Err(SQLError::Routine {
                sqlstate: "25001".into(),
                message: "CREATE INDEX CONCURRENTLY cannot run inside a transaction block".into(),
            });
        }
        let begin = self.with_storage_maintenance_scope(|_| {
            let registry = self.index_registry_context();
            let creation = self.index_creation_context();
            let name = creation
                .creation
                .resolve_index_table(&statement.table)
                .map_err(failure)?
                .ok_or_else(|| failure(SQLError::UnknownTable(statement.table.clone())))?;
            let table = binding::table(&registry, &name, RelationLockMode::ShareUpdateExclusive)?;
            statement.table = table.qualified_name();
            self.prepare_storage_maintenance_writer()?;
            let relation = creation::create(&creation, statement).map_err(failure)?;
            if let Some(relation) = relation {
                let pending = PendingIndex::created(&registry, &relation)?;
                return ConcurrentBuild::new(self, vec![pending]).map(Some);
            }
            Ok(None)
        });
        begin
            .and_then(|build| match build {
                Some(build) => self.finish_concurrent_build(build),
                None => Ok(()),
            })
            .map_err(|error| storage_error("CREATE INDEX", &error))
    }

    pub(super) fn finish_concurrent_build(
        &self,
        build: ConcurrentBuild<'_>,
    ) -> StorageBackendResult<()> {
        let first = build.first();
        let table = &first.row.table_name;
        let command = if first.original.is_some() {
            Command::ReindexConcurrently
        } else {
            Command::CreateConcurrently
        };
        let progress = self
            .begin_index_command(table, first.method, command, Some(first.initial_oid))
            .map_err(failure)?;
        let heap = self
            .require_table(table)
            .map_err(failure)?
            .relation_oids()
            .relation;
        build.run(
            self,
            &Participants {
                locks: &self.row_locks,
                session: self.session_id,
                pid: self.backend_process_id(),
                cancel: &self.runtime.cancellation,
                progress: progress.as_deref(),
            },
            heap,
        )
    }

    fn index_write<T>(
        &self,
        operation: impl FnOnce(&IndexRegistryContext<'_>) -> StorageBackendResult<T>,
    ) -> StorageBackendResult<T> {
        self.with_implicit_storage_definition_transaction(|engine| {
            operation(&engine.index_registry_context())
        })
    }
}

impl Transactions for Engine {
    fn build(
        &self,
        index: &PendingIndex,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<()> {
        self.with_storage_maintenance_scope(|engine| {
            if !index.projects_before_write() {
                engine.prepare_storage_maintenance_writer()?;
            }
            index.build(
                &engine.index_registry_context(),
                &engine.index_creation_context(),
                progress,
            )
        })
    }

    fn validate(
        &self,
        index: &PendingIndex,
        participants: &Participants<'_>,
    ) -> StorageBackendResult<uqa_execution::row_locks::TransactionSnapshot> {
        self.with_storage_maintenance_scope(|engine| {
            // Retain the horizon of the validation snapshot. Sampling again after commit could include later transactions.
            let mut snapshot = engine
                .session
                .transactions
                .lock()
                .first()
                .ok_or_else(|| {
                    StorageBackendError::Other(
                        "index validation has no transaction snapshot".into(),
                    )
                })?
                .snapshot_baseline
                .snapshot
                .clone();
            snapshot.release_handoff();
            let state = engine
                .require_table(&index.row.table_name)
                .map_err(failure)?;
            let fields = engine.physical_index_definitions()?.fields_for_index(
                &index.row.table_name,
                &index.binding,
                &state.columns.snapshot(),
            )?;
            let control = engine.query_retention_control().map_err(failure)?;
            let indexes = state.value_indexes.read();
            index.validate(
                participants,
                &fields,
                &indexes,
                engine.persistent_value_index_backend(&state),
                &control,
                || state.document_store.read().doc_ids(),
            )?;
            Ok(snapshot)
        })
    }

    fn publish(&self, indexes: &[PendingIndex]) -> StorageBackendResult<Vec<CatalogIndexRow>> {
        self.index_write(|registry| {
            concurrent::validate_or_swap(registry, &self.index_creation_context(), indexes)
        })
    }

    fn retire(&self, former: &[CatalogIndexRow]) -> StorageBackendResult<()> {
        self.index_write(|registry| concurrent::retire(registry, former))
    }

    fn remove(&self, former: &[CatalogIndexRow]) -> StorageBackendResult<()> {
        self.index_write(|registry| concurrent::remove(registry, former))
    }
}
