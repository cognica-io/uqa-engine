//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    standard_analyzer, Analyzer, BTreeMap, DocId, Document, DocumentStore, Engine, FieldName,
    HNSWIndex, IVFIndex, MemoryDocumentStore, MemoryVectorIndex, RelationIdentity, SQLError,
    StorageBackendError, StorageBackendResult, TableSchema, TableState, VectorFieldSchema,
    VectorIndex, VectorIndexOpenMode, VectorIndexSpec,
};
use crate::state::{BoundTableSecurity, TableContents, TableGeneration};
use crate::statistics::MaintenanceState;
use uqa_execution::catalog::definition_revision::TablePublicationKind;

/// Statistics belong to the relation, including when a prepared definition
/// reinstalls the same object under another name.
pub(crate) struct TableStatistics {
    pub columns: uqa_planner::ColumnStatistics,
    pub loaded: bool,
    pub dirty: bool,
    pub maintenance: MaintenanceState,
}

impl Default for TableStatistics {
    fn default() -> Self {
        Self {
            columns: uqa_planner::ColumnStatistics::default(),
            loaded: true,
            dirty: true,
            maintenance: MaintenanceState::default(),
        }
    }
}

/// A fresh set of physical stores for a newly allocated or prepared declaration.
pub(crate) struct NewTable {
    pub statistics: TableStatistics,
    pub object_id: [u8; 16],
    pub generation: TableGeneration,
    pub security: BoundTableSecurity,
    pub analyzer: Analyzer,
    pub fts_fields: Vec<FieldName>,
    pub columns: Vec<uqa_sql::ast::ColumnDef>,
    pub constraints: uqa_sql::ast::TableConstraintSet,
    pub next_id: u128,
    pub allocation_end: Option<uqa_storage::TupleLocation>,
    pub maps_integer_keys: bool,
}

impl TableState {
    pub(crate) fn storage_schema(
        &self,
        relation: RelationIdentity,
        columns: &[uqa_sql::ast::ColumnDef],
        security: &BoundTableSecurity,
        constraints_json: String,
    ) -> StorageBackendResult<TableSchema> {
        let analyzer_json =
            serde_json::to_string(&*self.analyzer.read()).map_err(StorageBackendError::from)?;
        let vector_fields: Vec<VectorFieldSchema> = self
            .vector_indexes
            .read()
            .iter()
            .map(|(field, idx)| VectorFieldSchema {
                field: field.clone(),
                dimensions: idx.dimensions(),
            })
            .collect();
        let columns_json = serde_json::to_string(columns).map_err(StorageBackendError::from)?;
        Ok(TableSchema {
            relation,
            security: security.row().into(),
            object_id: self.object_id(),
            storage_generation: self.storage_generation(),
            analyzer_json,
            fts_fields: self.fts_fields(),
            vector_fields,
            columns_json,
            constraints_json,
        })
    }
}

impl Engine {
    pub(crate) fn is_persistent(&self) -> bool {
        self.storage.catalog.is_some()
    }

    pub(crate) fn try_save_table_schema(
        &self,
        name: &str,
        table: &TableState,
    ) -> StorageBackendResult<()> {
        let columns = table.columns.read().clone();
        self.try_save_table_schema_with_columns(name, table, &columns)
    }

    pub(crate) fn try_save_table_schema_with_columns(
        &self,
        name: &str,
        table: &TableState,
        columns: &[uqa_sql::ast::ColumnDef],
    ) -> StorageBackendResult<()> {
        let constraints = table.declared_constraints(Some(*table.columns_declared.read()));
        self.try_save_table_schema_with_components(name, table, columns, &constraints)
    }

    pub(crate) fn try_save_table_schema_with_components(
        &self,
        name: &str,
        table: &TableState,
        columns: &[uqa_sql::ast::ColumnDef],
        constraints: &uqa_sql::ast::TableConstraintSet,
    ) -> StorageBackendResult<()> {
        let security = table.security();
        self.try_save_table_schema_with_components_and_security(
            name,
            table,
            columns,
            constraints,
            &security,
        )
    }

    pub(crate) fn try_save_table_schema_with_components_and_security(
        &self,
        name: &str,
        table: &TableState,
        columns: &[uqa_sql::ast::ColumnDef],
        constraints: &uqa_sql::ast::TableConstraintSet,
        security: &BoundTableSecurity,
    ) -> StorageBackendResult<()> {
        self.try_save_table_schema_candidate(
            name,
            table,
            columns,
            constraints,
            security,
            TablePublicationKind::Definition,
        )
    }

    pub(crate) fn try_save_table_schema_candidate(
        &self,
        name: &str,
        table: &TableState,
        columns: &[uqa_sql::ast::ColumnDef],
        constraints: &uqa_sql::ast::TableConstraintSet,
        security: &BoundTableSecurity,
        kind: TablePublicationKind,
    ) -> StorageBackendResult<()> {
        if kind != TablePublicationKind::ExpressionNames {
            self.session.record_catalog_tuple_write();
        }
        if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
            if kind != TablePublicationKind::ExpressionNames {
                self.note_prepared_table_change(table);
            }
            return Ok(());
        }
        let Some(catalog) = self.storage.catalog.as_ref() else {
            if kind != TablePublicationKind::ExpressionNames {
                self.note_prepared_table_change(table);
            }
            return Ok(());
        };
        // The table's state is the authority for the OIDs it was created with.
        let constraints = uqa_sql::ast::TableConstraintSet {
            catalog_oids: table.recorded_catalog_oids(),
            ..constraints.clone()
        };
        let constraints_json =
            uqa_execution::schema::indexes::constraint_names::encode_for_catalog(
                catalog.as_ref(),
                &constraints,
            )?;
        let schema = table.storage_schema(
            RelationIdentity::from_legacy_name(name).map_err(StorageBackendError::Other)?,
            columns,
            security,
            constraints_json,
        )?;
        if kind == TablePublicationKind::Truncate {
            catalog.save_truncated_table(&schema)?;
        } else {
            catalog.save_table(&schema)?;
        }
        if kind != TablePublicationKind::Declaration {
            uqa_execution::catalog::tuples::publication::queue_relation(
                catalog.as_ref(),
                &RelationIdentity::from_legacy_name(name).map_err(StorageBackendError::Other)?,
                table.object_id(),
                !constraints.checks.is_empty()
                    || !constraints.foreign_keys.is_empty()
                    || !constraints.key_constraints.is_empty()
                    || columns.iter().any(|column| {
                        column.not_null || column.check.is_some() || column.references.is_some()
                    }),
            )?;
        }
        self.note_table_catalog_changed();
        if kind != TablePublicationKind::ExpressionNames {
            uqa_execution::catalog::definition_revision::publish_table(
                catalog.as_ref(),
                table.object_id(),
            )?;
            self.note_prepared_table_change(table);
        }
        Ok(())
    }

    pub(crate) fn try_persist_table_schema(&self, table: &str) -> StorageBackendResult<bool> {
        let table_name = self
            .try_resolve_table_name(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        let t = self.try_table(&table_name)?.ok_or_else(|| {
            StorageBackendError::Other(format!("table `{table_name}` does not exist"))
        })?;
        self.try_save_table_schema(&table_name, &t)?;
        Ok(true)
    }

    /// Register a table. `fts_fields` is the list of field names that are
    /// tokenized into the inverted index when documents are inserted.
    /// Other fields are still stored in the document store but are not
    /// queryable via `text_match` / [`uqa_operators::TermOperator`].
    pub fn create_table(
        &self,
        name: impl Into<String>,
        analyzer: Analyzer,
        fts_fields: Vec<FieldName>,
    ) -> StorageBackendResult<()> {
        let raw_name = name.into();
        self.with_implicit_storage_transaction(move |engine| {
            let owner = engine
                .relation_creation_context()
                .bind_owner()
                .map_err(|error| StorageBackendError::backend("CREATE TABLE owner", error))?;
            engine.create_table_inner(
                &raw_name,
                analyzer,
                fts_fields,
                uqa_sql::ast::RelationPersistence::Permanent,
                uqa_sql::ast::OnCommitAction::PreserveRows,
                &owner,
            )
        })
    }

    /// Create a table whose name relation creation resolved, under the OIDs `CREATE TABLE` allocated for it or, when none are given, OIDs allocated now.
    #[expect(
        clippy::too_many_arguments,
        reason = "the lifecycle attributes and the OIDs a statement allocated are set once at creation"
    )]
    pub(crate) fn create_table_with_lifecycle(
        &self,
        name: &str,
        analyzer: Analyzer,
        fts_fields: Vec<FieldName>,
        persistence: uqa_sql::ast::RelationPersistence,
        on_commit: uqa_sql::ast::OnCommitAction,
        owner: &uqa_execution::catalog::security::roles::locking::RoleBinding,
        catalog_oids: Option<uqa_sql::catalog::relation_oids::RelationCatalogOids>,
    ) -> StorageBackendResult<()> {
        self.create_resolved_table(
            name,
            analyzer,
            fts_fields,
            persistence,
            on_commit,
            owner,
            catalog_oids,
        )
    }

    /// Create a table named through the API, whose name resolves among the durable schemas.
    fn create_table_inner(
        &self,
        raw_name: &str,
        analyzer: Analyzer,
        fts_fields: Vec<FieldName>,
        persistence: uqa_sql::ast::RelationPersistence,
        on_commit: uqa_sql::ast::OnCommitAction,
        owner: &uqa_execution::catalog::security::roles::locking::RoleBinding,
    ) -> StorageBackendResult<()> {
        let name = self.relation_creation_context().api_name(raw_name)?;
        self.create_resolved_table(
            &name,
            analyzer,
            fts_fields,
            persistence,
            on_commit,
            owner,
            None,
        )
    }

    fn allocate_table_catalog_oids(
        &self,
        name: &str,
        relation: &uqa_core::RelationIdentity,
    ) -> StorageBackendResult<uqa_sql::catalog::relation_oids::RelationCatalogOids> {
        self.relation_creation_context()
            .reserve_row_type_name(name)
            .map_err(|error| StorageBackendError::backend("CREATE TABLE name", error))?;
        self.catalog_identity_reservation_context()
            .allocator(uqa_execution::catalog::identity::allocate_catalog_object_id)
            .allocate_relation_oids(
                uqa_sql::catalog::relation_oids::RelationOidKind::Table,
                relation,
            )
            .map_err(|error| StorageBackendError::backend("CREATE TABLE OIDs", error))
    }

    /// Create a table under the canonical name that relation creation resolved, in the namespace and with the persistence it chose. `CREATE TABLE` passes the OIDs it allocated where `heap_create_with_catalog` allocates them; a table the API or `CREATE TABLE AS` creates reserves its row type name and takes its OIDs here.
    #[expect(
        clippy::too_many_arguments,
        reason = "the lifecycle attributes and the OIDs a statement allocated are set once at creation"
    )]
    fn create_resolved_table(
        &self,
        name: &str,
        analyzer: Analyzer,
        fts_fields: Vec<FieldName>,
        persistence: uqa_sql::ast::RelationPersistence,
        on_commit: uqa_sql::ast::OnCommitAction,
        owner: &uqa_execution::catalog::security::roles::locking::RoleBinding,
        catalog_oids: Option<uqa_sql::catalog::relation_oids::RelationCatalogOids>,
    ) -> StorageBackendResult<()> {
        let relation = Self::resolved_relation_identity(name)?;
        if let Some(kind) = self.relation_kind_at(name)? {
            return Err(StorageBackendError::Other(format!(
                "relation `{name}` already exists as {kind}"
            )));
        }
        self.relation_creation_context()
            .retain_owner(owner)
            .map_err(|error| StorageBackendError::backend("CREATE TABLE owner", error))?;
        let catalog_oids = match catalog_oids {
            Some(oids) => oids,
            None => self.allocate_table_catalog_oids(name, &relation)?,
        };
        let row_type_array_name = uqa_execution::schema::types::arrays::reserve_array_name(
            &self.relation_creation_context(),
            &relation.schema,
            &relation.name,
        )
        .map_err(|error| StorageBackendError::backend("CREATE TABLE array type", error))?;
        let storage_generation = crate::new_table_storage_generation()?;
        let security = self.relation_creation_context().declare_table_security(
            owner.identity(),
            &relation.schema,
            [],
            None,
        )?;
        self.publish_new_table(
            name,
            relation,
            NewTable {
                statistics: TableStatistics::default(),
                object_id: crate::new_table_object_id()?,
                generation: TableGeneration::new(storage_generation),
                security,
                analyzer,
                fts_fields,
                columns: Vec::new(),
                constraints: uqa_sql::ast::TableConstraintSet {
                    columns_declared: Some(false),
                    persistence,
                    on_commit,
                    catalog_oids: Some(catalog_oids),
                    row_type_array_name: Some(row_type_array_name),
                    ..Default::default()
                },
                next_id: 1,
                maps_integer_keys: true,
                allocation_end: None,
            },
        )
    }

    pub(crate) fn publish_new_table(
        &self,
        name: &str,
        relation: RelationIdentity,
        declaration: NewTable,
    ) -> StorageBackendResult<()> {
        let NewTable {
            statistics,
            object_id,
            generation,
            security,
            analyzer,
            fts_fields,
            columns,
            constraints,
            next_id,
            allocation_end,
            maps_integer_keys,
        } = declaration;
        let persistence = constraints.persistence;
        let default_revision = (!fts_fields.is_empty())
            .then(|| analyzer.compile_with_resources(&self.analyzer_resources()))
            .transpose()?;
        let analyzer = match &default_revision {
            Some(revision) => revision.descriptor().configuration()?,
            None => analyzer,
        };
        let backend = self
            .storage
            .backend
            .as_deref()
            .filter(|_| persistence != uqa_sql::ast::RelationPersistence::Temporary);
        let docs: Box<dyn DocumentStore> = match backend {
            Some(backend) => backend.document_store(name),
            None => Box::new(MemoryDocumentStore::new()),
        };
        let inv = self.open_text_index(backend, name, analyzer.clone())?;
        let contents = TableContents {
            object_id,
            storage_generation: generation,
            security: uqa_sql::catalog::table_metadata::TableMetadata::new(security),
            documents: docs.into(),
            text: inv.into(),
            vectors: self.storage.memory_vector_indexes(persistence),
            values: self.storage.memory_value_indexes(persistence),
            fts_fields: uqa_sql::catalog::table_metadata::TableMetadata::new(fts_fields),
            columns: uqa_sql::catalog::table_definition::TableDefinition::new(&columns)
                .map_err(crate::state::table_publication_error)?,
            constraints: uqa_sql::catalog::table_definition::NativeTableConstraints::new(
                constraints,
            )
            .map_err(crate::state::table_publication_error)?,
            analyzer: uqa_analysis::AnalyzerDefinition::new(analyzer),
            next_id,
            heap_retirements: uqa_storage::mvcc::HeapRetirements::default(),
            tuple_versions: self.storage.table_tuple_versions(persistence),
            maps_integer_keys,
            statistics: statistics.columns,
            statistics_loaded: statistics.loaded,
            statistics_dirty: statistics.dirty,
            maintenance: statistics.maintenance,
        };
        let table = contents.into_state(None)?;
        if let crate::state::TableTupleVersions::Memory(versions) = &table.tuple_versions {
            versions
                .write()
                .restore_allocation(table.document_id_namespace(), allocation_end)?;
        }
        self.publish_created_table(name, relation, table, default_revision)
    }

    fn publish_created_table(
        &self,
        name: &str,
        relation: RelationIdentity,
        table: TableState,
        default_revision: Option<std::sync::Arc<uqa_analysis::CompiledAnalyzer>>,
    ) -> StorageBackendResult<()> {
        let persistence = table.persistence;
        let table_arc = self.storage.table_state(table, None)?;
        if self.is_persistent() && persistence != uqa_sql::ast::RelationPersistence::Temporary {
            self.try_save_table_schema(name, &table_arc)?;
        }
        let analyzer_bindings =
            self.initialize_table_analyzer_bindings(name, &table_arc, default_revision)?;
        self.note_prepared_table_change(&table_arc);
        self.storage
            .tables
            .write()
            .insert(relation, std::sync::Arc::clone(&table_arc))?;
        self.session.record_heap_change(
            &self.statistics.cumulative,
            &table_arc,
            uqa_execution::cumulative::relations::HeapChange::Create,
        );
        *self.durable.table_field_analyzers.write() = analyzer_bindings;
        self.clear_regtype_output_cache();
        if persistence == uqa_sql::ast::RelationPersistence::Temporary {
            self.session.record_temporary_access();
            self.note_table_catalog_changed();
        }
        Ok(())
    }

    /// Register a vector field on a table. Existing document values in the
    /// same field are indexed immediately; later calls to [`Engine::add_vector`]
    /// or [`Engine::add_document_with_vectors`] keep it current. `CREATE INDEX
    /// ... USING ivf` or `CREATE INDEX ... USING hnsw` upgrades the field to
    /// the corresponding approximate backend.
    pub fn create_vector_field(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
    ) -> StorageBackendResult<bool> {
        let field = field.into();
        self.with_implicit_storage_definition_transaction(|engine| {
            engine.install_vector_field(
                table,
                field,
                dimensions,
                VectorIndexSpec::BruteForce,
                false,
                true,
            )
        })
    }

    pub(crate) fn rebuild_vector_field_with_spec(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<bool> {
        let field = field.into();
        self.with_implicit_storage_transaction(|engine| {
            engine.rebuild_vector_field_in_transaction(table, field, dimensions, spec)
        })
    }

    pub(crate) fn rebuild_vector_field_in_transaction(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<bool> {
        self.install_vector_field(table, field.into(), dimensions, spec, true, true)
    }

    pub(crate) fn rebuild_vector_field(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
    ) -> StorageBackendResult<bool> {
        self.rebuild_vector_field_with_spec(table, field, dimensions, VectorIndexSpec::BruteForce)
    }

    pub(crate) fn drop_vector_field_index(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
    ) -> StorageBackendResult<bool> {
        self.rebuild_vector_field(table, field, dimensions)
    }

    pub(crate) fn drop_vector_index_metadata(
        &self,
        table: &str,
        field: &str,
    ) -> StorageBackendResult<()> {
        if let Some(backend) = self.storage.backend.as_ref() {
            backend.drop_vector_index_metadata(table, field)?;
        }
        Ok(())
    }

    pub(crate) fn restore_vector_field_index(
        &self,
        table: &str,
        field: impl Into<FieldName>,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<bool> {
        let t = self
            .try_table(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        let field = field.into();
        let idx = self.build_vector_index_for_restore(table, &field, dimensions, spec)?;
        t.vector_indexes.write().live_mut()?.insert(field, idx)?;
        Ok(true)
    }

    pub(crate) fn restore_fts_field_from_catalog(
        &self,
        table: &str,
        field: &str,
        analyzer: Option<&str>,
    ) -> Result<(), String> {
        let t = self
            .try_table(table)
            .map_err(|err| format!("resolve table `{table}`: {err}"))?
            .ok_or_else(|| format!("unknown table `{table}`"))?;
        if let Some(analyzer_name) = analyzer {
            let bindings = self.durable.table_field_analyzers.read();
            let binding = bindings
                .get(&(table.to_owned(), field.to_owned()))
                .ok_or_else(|| "GIN field has no restored analyzer binding".to_owned())?;
            if binding.owner != uqa_storage::AnalyzerBindingOwner::Gin
                || binding.index.name.as_deref() != Some(analyzer_name.trim())
            {
                return Err("GIN field conflicts with restored analyzer ownership".into());
            }
        }
        {
            let mut fts = t.fts_fields.write();
            if !fts.iter().any(|f| f == field) {
                fts.push(field.to_string());
            }
        }
        Ok(())
    }

    pub(crate) fn install_vector_field(
        &self,
        table: &str,
        field: FieldName,
        dimensions: u32,
        spec: VectorIndexSpec,
        replace_existing: bool,
        persist_schema: bool,
    ) -> StorageBackendResult<bool> {
        let Some(table_name) = self.try_resolve_table_name(table)? else {
            return Err(StorageBackendError::Other(format!(
                "table `{table}` does not exist"
            )));
        };
        let Some(t) = self.try_table(&table_name)? else {
            return Err(StorageBackendError::Other(format!(
                "table `{table_name}` disappeared while installing vector field `{field}`"
            )));
        };
        if !replace_existing {
            if let Some(existing) = t.vector_indexes.read().get(&field) {
                let existing_dimensions = existing.dimensions();
                if existing_dimensions == dimensions {
                    return Ok(false);
                }
                return Err(StorageBackendError::Other(format!(
                    "vector field `{table_name}.{field}` has dimension {existing_dimensions}, requested {dimensions}"
                )));
            }
        }
        let mut idx = self.build_vector_index(&table_name, &field, dimensions, spec)?;
        if idx.count()? == 0 {
            Self::backfill_vector_index(&t, &field, idx.as_mut())?;
        }
        idx.initialize()?;
        let old = t
            .vector_indexes
            .write()
            .live_mut()?
            .insert(field.clone(), idx)?;
        if persist_schema && self.is_persistent() {
            if let Err(err) = self.try_save_table_schema(&table_name, &t) {
                let mut vectors = t.vector_indexes.write();
                let mut indexes = vectors.live_mut()?;
                indexes.remove(&field)?;
                if let Some(old) = old {
                    indexes.insert_handle(field, old)?;
                }
                return Err(err);
            }
        }
        Ok(true)
    }

    fn build_vector_index(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        self.build_vector_index_with_mode(
            table,
            field,
            dimensions,
            spec,
            VectorIndexOpenMode::Create,
        )
    }

    pub(crate) fn build_vector_index_for_restore(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        self.build_vector_index_with_mode(
            table,
            field,
            dimensions,
            spec,
            VectorIndexOpenMode::Restore,
        )
    }

    pub(crate) fn build_vector_index_with_mode(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
        mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        // Callers pass the canonical name after resolving the table. Looking
        // it up in the already-loaded registry is essential during catalog
        // restoration: a normal `try_table` lookup would recursively enter
        // catalog synchronization while its mutex is already held.
        if let VectorIndexSpec::DiskANN(parameters) = spec {
            let row = uqa_execution::catalog::index::vectors::field_index(
                self.durable.catalog_indexes.read().values(),
                table,
                field,
            )?
            .cloned()
            .ok_or_else(|| {
                StorageBackendError::Other("DiskANN field has no catalog index".into())
            })?;
            return self.build_catalog_diskann_index(&row, field, dimensions, parameters, mode);
        }
        let relation =
            RelationIdentity::from_legacy_name(table).map_err(StorageBackendError::Other)?;
        let temporary = self
            .storage
            .tables
            .read()
            .get(&relation)
            .is_some_and(|table| table.persistence == uqa_sql::ast::RelationPersistence::Temporary);
        if temporary {
            Self::memory_vector_index(dimensions, spec)
        } else if let Some(backend) = self.storage.backend.as_ref() {
            backend.vector_index(table, field, dimensions, spec, mode)
        } else {
            Self::memory_vector_index(dimensions, spec)
        }
    }

    fn memory_vector_index(
        dimensions: u32,
        spec: VectorIndexSpec,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        let index: Box<dyn VectorIndex> = match spec {
            VectorIndexSpec::DiskANN(_) => {
                return Err(StorageBackendError::Other(
                    "DiskANN requires its retained resource and catalog binding".into(),
                ))
            }
            VectorIndexSpec::BruteForce => Box::new(MemoryVectorIndex::new(dimensions)),
            VectorIndexSpec::IVF(params) => Box::new(IVFIndex::with_params(
                dimensions,
                params.nlist,
                params.nprobe,
                params.train_threshold,
            )),
            VectorIndexSpec::HNSW(params) => Box::new(HNSWIndex::with_params(dimensions, params)?),
        };
        Ok(index)
    }

    fn backfill_vector_index(
        table: &TableState,
        field: &str,
        idx: &mut dyn VectorIndex,
    ) -> StorageBackendResult<()> {
        let docs = table.document_store.read().snapshot()?;
        for (doc_id, document) in docs.iter_all()? {
            let Some(value) = document.get(field) else {
                continue;
            };
            if let Some(vectors) = Self::field_index_vectors(table, field, value)
                .map_err(|error| StorageBackendError::Other(error.to_string()))?
            {
                idx.add_many(doc_id, vectors)?;
            }
        }
        Ok(())
    }

    pub fn add_vector(
        &self,
        table: &str,
        doc_id: DocId,
        field: &str,
        vector: Vec<f32>,
    ) -> Result<bool, SQLError> {
        self.with_implicit_row_write_transaction(
            table,
            doc_id,
            uqa_sql::ast::LockStrength::ForNoKeyUpdate,
            |engine| engine.add_vector_inner(table, doc_id, field, vector),
        )
    }

    fn add_vector_inner(
        &self,
        table: &str,
        doc_id: DocId,
        field: &str,
        vector: Vec<f32>,
    ) -> Result<bool, SQLError> {
        let Some(t) = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let mut registrations = t.vector_indexes.write();
        let mut idxs = registrations.live_mut().map_err(|error| {
            uqa_execution::storage_errors::storage_error("write vector registrations", &error)
        })?;
        let Some(idx) = idxs.get_mut(field) else {
            return Err(SQLError::TypeMismatch(format!(
                "vector field `{table}.{field}` is not registered"
            )));
        };
        uqa_execution::serializable::vector::observe_write(
            self,
            table,
            &t.columns.snapshot(),
            field,
            &*idx,
            doc_id,
            uqa_execution::serializable::vector::VectorChange::Single(&vector),
        )?;
        idx.add(doc_id, vector)
            .map_err(|error| SQLError::Internal(format!("index document vector: {error}")))?;
        drop(registrations);
        self.note_table_data_changed();
        self.note_row_changed(table, doc_id)?;
        Ok(true)
    }

    pub fn add_vector_values(
        &self,
        table: &str,
        doc_id: DocId,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> Result<bool, SQLError> {
        self.with_implicit_row_write_transaction(
            table,
            doc_id,
            uqa_sql::ast::LockStrength::ForNoKeyUpdate,
            |engine| engine.add_vector_values_inner(table, doc_id, field, vectors),
        )
    }

    fn add_vector_values_inner(
        &self,
        table: &str,
        doc_id: DocId,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> Result<bool, SQLError> {
        let Some(t) = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let mut registrations = t.vector_indexes.write();
        let mut idxs = registrations.live_mut().map_err(|error| {
            uqa_execution::storage_errors::storage_error("write vector registrations", &error)
        })?;
        let Some(idx) = idxs.get_mut(field) else {
            return Err(SQLError::TypeMismatch(format!(
                "vector field `{table}.{field}` is not registered"
            )));
        };
        uqa_execution::serializable::vector::observe_write(
            self,
            table,
            &t.columns.snapshot(),
            field,
            &*idx,
            doc_id,
            uqa_execution::serializable::vector::VectorChange::Tensor(&vectors),
        )?;
        idx.add_many(doc_id, vectors)
            .map_err(|error| SQLError::Internal(format!("index document vectors: {error}")))?;
        drop(registrations);
        self.note_table_data_changed();
        self.note_row_changed(table, doc_id)?;
        Ok(true)
    }

    pub(crate) fn validate_vector_values(
        &self,
        table: &str,
        vectors: &BTreeMap<FieldName, Vec<Vec<f32>>>,
    ) -> Result<(), SQLError> {
        let Some(t) = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let indexes = t.vector_indexes.read();
        for (field, values) in vectors {
            let Some(index) = indexes.get(field) else {
                return Err(SQLError::UnknownColumn(format!("{table}.{field}")));
            };
            let expected = usize::try_from(index.dimensions()).map_err(|_| {
                SQLError::TypeMismatch(format!(
                    "vector field `{table}.{field}` dimension exceeds the platform usize range"
                ))
            })?;
            if let Some(vector) = values.iter().find(|vector| vector.len() != expected) {
                return Err(SQLError::VectorDimMismatch {
                    expected,
                    actual: vector.len(),
                });
            }
            if let Some((ordinal, component, value)) =
                values.iter().enumerate().find_map(|(ordinal, vector)| {
                    vector
                        .iter()
                        .copied()
                        .enumerate()
                        .find(|(_, value)| !value.is_finite())
                        .map(|(component, value)| (ordinal, component, value))
                })
            {
                return Err(SQLError::TypeMismatch(format!(
                    "vector field `{table}.{field}` vector {ordinal} component {component} must be finite, got {value}"
                )));
            }
        }
        Ok(())
    }

    pub fn add_document_with_vectors(
        &self,
        table: &str,
        doc_id: DocId,
        document: Document,
        vectors: BTreeMap<FieldName, Vec<f32>>,
    ) -> Result<(), SQLError> {
        let vector_values = vectors
            .into_iter()
            .map(|(field, vector)| (field, vec![vector]))
            .collect();
        self.add_document_with_vector_values(table, doc_id, document, vector_values)
    }

    pub fn add_document_with_vector_values(
        &self,
        table: &str,
        doc_id: DocId,
        document: Document,
        vectors: BTreeMap<FieldName, Vec<Vec<f32>>>,
    ) -> Result<(), SQLError> {
        self.with_evaluating_row_write_transaction(
            table,
            doc_id,
            uqa_sql::ast::LockStrength::ForUpdate,
            |engine| {
                engine.add_document_with_vector_values_inner(
                    table,
                    doc_id,
                    document,
                    vectors,
                    uqa_execution::mutation::publication::InsertedIdentity::Unknown,
                )
            },
        )
    }

    pub(crate) fn add_document_with_vector_values_inner(
        &self,
        table: &str,
        doc_id: DocId,
        document: Document,
        vectors: BTreeMap<FieldName, Vec<Vec<f32>>>,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
    ) -> Result<(), SQLError> {
        self.validate_vector_values(table, &vectors)?;
        self.add_document_impl(table, doc_id, document, inserted)?;
        self.publish_document_vectors(table, doc_id, vectors)
    }

    pub(crate) fn add_prepared_document_with_vector_values(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
        vectors: BTreeMap<FieldName, Vec<Vec<f32>>>,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
        index_fts: bool,
    ) -> Result<(), SQLError> {
        self.with_inserted_row_write_transaction(table, doc_id, inserted, |engine| {
            engine.add_prepared_stored_document_with_vector_values_inner(
                table, doc_id, document, vectors, inserted, index_fts,
            )
        })
    }

    pub(crate) fn add_prepared_stored_document_with_vector_values_inner(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
        vectors: BTreeMap<FieldName, Vec<Vec<f32>>>,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
        index_fts: bool,
    ) -> Result<(), SQLError> {
        self.validate_vector_values(table, &vectors)?;
        self.add_prepared_stored_document_impl(table, doc_id, document, inserted, index_fts)?;
        self.publish_document_vectors(table, doc_id, vectors)
    }

    pub(crate) fn publish_document_vectors(
        &self,
        table: &str,
        doc_id: DocId,
        vectors: BTreeMap<FieldName, Vec<Vec<f32>>>,
    ) -> Result<(), SQLError> {
        for (field, vectors) in vectors {
            self.add_vector_values_inner(table, doc_id, &field, vectors)?;
        }
        Ok(())
    }

    pub fn create_default_table(
        &self,
        name: impl Into<String>,
        fts_fields: Vec<FieldName>,
    ) -> StorageBackendResult<()> {
        self.create_table(name, standard_analyzer("english"), fts_fields)
    }
}
mod diskann;
