//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep provider admission separate from key projection. Concurrent builds promote their transaction only after the initial heap scan.

use crate::{Engine, StorageBackendError, StorageBackendResult, TableState};
use uqa_execution::{
    catalog::index::physical::versions::Versions, schema::indexes::creation::IndexBuildCommand,
    storage_errors::catalog_read_error,
};
use uqa_sql::{catalog::index::IndexCatalogIdentity, schema::indexes::options::IndexBuilder};
use uqa_storage::{read_control::StorageReadControl, CatalogIndexRow};

impl Engine {
    fn index_build_table(&self, name: &str) -> StorageBackendResult<std::sync::Arc<TableState>> {
        self.require_table(name)
            .map_err(|error| catalog_read_error("index table", error))
    }

    fn index_versions(
        table: &TableState,
        ids: &[uqa_core::DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Versions> {
        let store = table.document_store.read();
        Versions::read(&**store, ids, control)
    }

    /// Replace only the selected physical keys. The uniqueness pass can already own a checked projection.
    pub(crate) fn rebuild_index_values(
        &self,
        row: &CatalogIndexRow,
        binding: &IndexCatalogIdentity,
        command: IndexBuildCommand<'_>,
    ) -> StorageBackendResult<()> {
        let table = &row.table_name;
        let mut state = self.index_build_table(table)?;
        let physical = self.physical_index_definitions()?;
        let columns = state.columns.snapshot();
        let mut fields = physical.fields_for_index(table, binding, &columns)?;
        let key = physical.build_key(table, binding, &columns);
        let target = key.as_ref().zip(command.progress);
        let delayed = command.statement.mode.concurrent()
            && matches!(command.builder, IndexBuilder::BTree | IndexBuilder::Hash);
        let control = self
            .query_retention_control()
            .map_err(|error| catalog_read_error("index build", error))?;
        let ids = state.document_store.read().doc_ids()?;
        let source = delayed
            .then(|| Self::index_versions(&state, &ids, &control))
            .transpose()?;
        let mut checked = self.checked_index_values(row, binding, command)?;
        fields.retain(|field| checked.as_ref().is_none_or(|values| field != &values.field));
        let progress = target
            .filter(|(key, _)| fields.contains(key))
            .map(|(_, progress)| progress);
        let mut values = if fields.is_empty() {
            Vec::new()
        } else {
            self.project_value_index_rows_many(&state, table, &fields, &ids, progress)?
        };
        if let Some(source) = source {
            self.prepare_storage_maintenance_writer()?;
            self.refresh_explicit_statement_snapshot()
                .map_err(|error| catalog_read_error("refresh index snapshot", error))?;
            state = self.index_build_table(table)?;
            let current = state.document_store.read().doc_ids()?;
            let latest = Self::index_versions(&state, &current, &control)?;
            let changes = source.reconcile(&latest, &mut values, &control)?;
            if changes.modified && (checked.is_some() || command.statement.unique) {
                // A new or replaced key can conflict with any retained key in the SQL comparison order.
                checked = self.checked_index_values(row, binding, command)?;
            }
            if !changes.project.is_empty() && !fields.is_empty() {
                let additions = self.project_value_index_rows_many(
                    &state,
                    table,
                    &fields,
                    &changes.project,
                    None,
                )?;
                for (entries, delta) in values.iter_mut().zip(additions) {
                    entries.extend(delta);
                    entries.sort_unstable_by_key(|row| row.0);
                }
            }
        }
        if let Some(checked) = checked {
            self.publish_checked_index(table, checked, command)?;
        }
        self.publish_value_indexes(
            table,
            &state,
            &fields,
            self.persistent_value_index_backend(&state),
            target,
            values,
        )?;
        let rows = self
            .table_doc_count(table)
            .map_err(|error| StorageBackendError::backend("reindex population", error))?;
        self.record_index_populations(table, &state, rows, Some(binding.identity.object_id))
    }
}
