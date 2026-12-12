//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain document guards, index definitions and physical publication handles for execution-owned index work.

use super::{
    BTreeMap, DocId, SQLError, StorageBackendResult, TableState, Value, ValueIndexCache,
    ValueIndexKey,
};
use crate::Engine;
use uqa_execution::catalog::index::physical::PhysicalIndexDefinitions;

use uqa_execution::schema::indexes::progress::IndexBuildProgress;

struct RetainedIndexDocuments<'a>(&'a TableState, Option<&'a dyn IndexBuildProgress>);

impl uqa_execution::catalog::index::physical::rebuild::IndexDocuments
    for RetainedIndexDocuments<'_>
{
    fn progress(&self) -> Option<&dyn IndexBuildProgress> {
        self.1
    }
    fn read(
        &self,
    ) -> Box<
        dyn std::ops::Deref<Target = uqa_storage::StorageHandle<dyn uqa_storage::DocumentStore>>
            + '_,
    > {
        Box::new(self.0.document_store.read())
    }
}

impl Engine {
    pub(crate) fn install_checked_index(
        &self,
        row: &uqa_storage::CatalogIndexRow,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
        command: uqa_execution::schema::indexes::creation::IndexBuildCommand<'_>,
    ) -> StorageBackendResult<Option<ValueIndexKey>> {
        let Some(values) = self.checked_index_values(row, binding, command)? else {
            return Ok(None);
        };
        self.publish_checked_index(&row.table_name, values, command)
            .map(Some)
    }

    pub(super) fn checked_index_values(
        &self,
        row: &uqa_storage::CatalogIndexRow,
        binding: &uqa_sql::catalog::index::IndexCatalogIdentity,
        command: uqa_execution::schema::indexes::creation::IndexBuildCommand<'_>,
    ) -> StorageBackendResult<
        Option<uqa_execution::catalog::index::physical::build::CheckedIndexValues>,
    > {
        let build = || {
            let state = self.require_table(&row.table_name)?;
            let control = self.query_retention_control()?;
            let definitions = self.physical_index_definitions().map_err(|error| {
                uqa_execution::storage_errors::storage_error("resolve index for build", &error)
            })?;
            definitions.check_build(command, row, binding, &state.columns.snapshot(), &control)
        };
        build()
            .map_err(|error| uqa_storage::StorageBackendError::backend("build index keys", error))
    }

    pub(super) fn publish_checked_index(
        &self,
        table: &str,
        values: uqa_execution::catalog::index::physical::build::CheckedIndexValues,
        command: uqa_execution::schema::indexes::creation::IndexBuildCommand<'_>,
    ) -> StorageBackendResult<ValueIndexKey> {
        let install = || -> Result<(), SQLError> {
            let state = self.require_table(table)?;
            let control = self.query_retention_control()?;
            let cache = values.install(
                self.persistent_value_index_backend(&state),
                table,
                command,
                &control,
            )?;
            state
                .value_indexes
                .write()
                .insert(values.field.clone(), cache)
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error("install checked index", &error)
                })?;
            Ok(())
        };
        install().map_err(|error| {
            uqa_storage::StorageBackendError::backend("install checked index", error)
        })?;
        Ok(values.field)
    }

    pub(crate) fn observe_value_index_write(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
        had_old: bool,
        cached_old: Option<&BTreeMap<ValueIndexKey, Value>>,
        new: Option<&BTreeMap<ValueIndexKey, Value>>,
    ) -> Result<(), SQLError> {
        use uqa_execution::serializable::column_index::{
            ColumnIndexChange, SerializableColumnWrites,
        };
        let object = (state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
            .then_some(state.object_id());
        let Some(writer) = SerializableColumnWrites::new(
            self.storage.backend.as_deref(),
            object,
            &self.runtime.cancellation,
        )?
        else {
            return Ok(());
        };
        let definitions = self.physical_index_definitions().map_err(|error| {
            uqa_execution::storage_errors::storage_error("retain index definitions", &error)
        })?;
        writer.observe(ColumnIndexChange {
            table,
            columns: &state.columns.snapshot(),
            constraints: &state.key_constraints.snapshot(),
            definitions: &definitions,
            documents: &RetainedIndexDocuments(state, None),
            doc_id,
            had_old,
            cached_old,
            new,
        })
    }

    pub(crate) fn physical_index_definitions(
        &self,
    ) -> StorageBackendResult<std::sync::Arc<PhysicalIndexDefinitions>> {
        self.runtime
            .physical_index_cache
            .bind(self.durable.catalog_indexes.snapshot())
    }

    pub(crate) fn value_indexable_fields(
        &self,
        table: &str,
    ) -> StorageBackendResult<Vec<ValueIndexKey>> {
        let Some(name) = self.try_resolve_table_name(table)? else {
            return Ok(Vec::new());
        };
        let Some(state) = self.try_table(&name)? else {
            return Ok(Vec::new());
        };
        self.value_indexable_fields_in_state(&name, &state)
    }

    pub(super) fn value_indexable_fields_in_state(
        &self,
        name: &str,
        state: &TableState,
    ) -> StorageBackendResult<Vec<ValueIndexKey>> {
        self.physical_index_definitions()?.indexable_fields(
            name,
            &state.columns.snapshot(),
            &state.key_constraints.snapshot(),
        )
    }

    /// Build the accelerator of `field` for the use the table's indexes give it: a search key, or the stored values of a column they only carry.
    pub(super) fn build_value_index(
        &self,
        name: &str,
        state: &TableState,
        field: &ValueIndexKey,
        values: Vec<(DocId, Value)>,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<ValueIndexCache> {
        let carried = self.value_index_carried_fields(name, state)?;
        self.build_value_index_as(field, carried.contains(field), values, progress)
    }

    pub(super) fn build_value_index_as(
        &self,
        field: &ValueIndexKey,
        carried: bool,
        values: Vec<(DocId, Value)>,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<ValueIndexCache> {
        let build = || {
            let control = self.query_retention_control()?;
            uqa_execution::catalog::index::value::ValueIndexBuilder::from_index_values(
                field,
                carried,
                self.work_mem_bytes()?,
                values,
                &control,
                progress,
            )
        };
        build().map_err(|error| super::StorageBackendError::backend("build value cache", error))
    }

    pub(super) fn hydrate_value_index_cache(
        &self,
        table: &str,
        state: &TableState,
        field: &ValueIndexKey,
        backend: Option<&dyn uqa_storage::PersistentStorageBackend>,
    ) -> StorageBackendResult<ValueIndexCache> {
        let definitions = self.physical_index_definitions()?;
        let carried = self
            .value_index_carried_fields(table, state)?
            .contains(field);
        let hydrate = || {
            uqa_execution::catalog::index::physical::hydration::ValueIndexHydration {
                documents: &RetainedIndexDocuments(state, None),
                definitions: &definitions,
                expressions: self.constraint_execution_context().index_expressions(),
                table,
                field,
                work_mem_bytes: self.work_mem_bytes()?,
                control: &self.query_retention_control()?,
            }
            .build(carried, |visit| match backend {
                Some(backend) => backend.visit_btree_index_entries(table, field, visit),
                None => Ok(false),
            })
        };
        hydrate().map_err(|error| super::StorageBackendError::backend("hydrate value cache", error))
    }

    pub(super) fn value_index_carried_fields(
        &self,
        name: &str,
        state: &TableState,
    ) -> StorageBackendResult<std::collections::BTreeSet<ValueIndexKey>> {
        Ok(self.physical_index_definitions()?.carried_fields(
            name,
            &state.columns.snapshot(),
            &state.key_constraints.snapshot(),
        ))
    }

    pub(crate) fn value_index_document_values(
        &self,
        table: &str,
        fields: &[ValueIndexKey],
        document: &BTreeMap<String, Value>,
        prepared: Option<&BTreeMap<String, Value>>,
    ) -> Result<BTreeMap<ValueIndexKey, Value>, SQLError> {
        self.physical_index_definitions()
            .map_err(|error| uqa_sql::catalog::errors::storage_error("index definitions", &error))?
            .document_values_with_prepared_keys(
                self.constraint_execution_context()
                    .index_expressions()
                    .with_control(self.query_retention_control()?.production_control()),
                table,
                fields,
                document,
                prepared,
            )
    }

    pub(super) fn project_value_index_rows(
        &self,
        table: &TableState,
        table_name: &str,
        field: &ValueIndexKey,
        ids: &[DocId],
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<Vec<(DocId, Value)>> {
        Ok(self
            .project_value_index_rows_many(
                table,
                table_name,
                std::slice::from_ref(field),
                ids,
                progress,
            )?
            .pop()
            .unwrap_or_default())
    }

    pub(super) fn project_value_index_rows_many(
        &self,
        table: &TableState,
        table_name: &str,
        fields: &[ValueIndexKey],
        ids: &[DocId],
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<Vec<Vec<(DocId, Value)>>> {
        let control = self
            .query_retention_control()
            .map_err(|error| super::StorageBackendError::backend("index rebuild", error))?;
        uqa_execution::catalog::index::physical::rebuild::project(
            &RetainedIndexDocuments(table, progress),
            self.physical_index_definitions()?.as_ref(),
            self.constraint_execution_context()
                .index_expressions()
                .with_control(control.production_control()),
            table_name,
            fields,
            ids,
        )
    }

    pub(super) fn rebuild_value_indexes(
        &self,
        table_name: &str,
        table: &TableState,
        fields: &[ValueIndexKey],
        backend: Option<&dyn uqa_storage::PersistentStorageBackend>,
        target: Option<(&ValueIndexKey, &dyn IndexBuildProgress)>,
    ) -> StorageBackendResult<()> {
        if fields.is_empty() {
            return Ok(());
        }
        let progress = target
            .filter(|(key, _)| fields.contains(key))
            .map(|(_, progress)| progress);
        let ids = table.document_store.read().doc_ids()?;
        let values =
            self.project_value_index_rows_many(table, table_name, fields, &ids, progress)?;
        self.publish_value_indexes(table_name, table, fields, backend, target, values)
    }

    pub(super) fn publish_value_indexes(
        &self,
        table_name: &str,
        table: &TableState,
        fields: &[ValueIndexKey],
        backend: Option<&dyn uqa_storage::PersistentStorageBackend>,
        target: Option<(&ValueIndexKey, &dyn IndexBuildProgress)>,
        values: Vec<Vec<(DocId, Value)>>,
    ) -> StorageBackendResult<()> {
        if fields.is_empty() {
            return Ok(());
        }
        if let Some(backend) = backend {
            let replacements = fields
                .iter()
                .zip(&values)
                .map(|(field, values)| (field, values.as_slice()))
                .collect::<Vec<_>>();
            backend.replace_btree_indexes(table_name, &replacements)?;
        }
        let carried = self.value_index_carried_fields(table_name, table)?;
        let mut indexes = table.value_indexes.write();
        for (field, values) in fields.iter().zip(values) {
            let progress = target
                .filter(|(key, _)| *key == field)
                .map(|(_, progress)| progress);
            indexes.insert(
                field.clone(),
                self.build_value_index_as(field, carried.contains(field), values, progress)?,
            )?;
        }
        Ok(())
    }

    pub(crate) fn persistent_value_index_document_values(
        &self,
        table: &str,
        document: &BTreeMap<String, Value>,
        prepared: Option<&BTreeMap<String, Value>>,
    ) -> Result<Option<BTreeMap<ValueIndexKey, Value>>, SQLError> {
        if !self
            .storage
            .backend
            .as_ref()
            .is_some_and(|backend| backend.persists_btree_indexes())
        {
            return Ok(None);
        }
        let table_name = self
            .try_resolve_table_name(table)
            .map_err(|error| SQLError::Internal(error.to_string()))?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        if self.value_index_table_is_temporary(&table_name)? {
            return Ok(None);
        }
        let fields = self
            .value_indexable_fields(&table_name)
            .map_err(|error| SQLError::Internal(error.to_string()))?;
        self.value_index_document_values(&table_name, &fields, document, prepared)
            .map(Some)
    }
}
