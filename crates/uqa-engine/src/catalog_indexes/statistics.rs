//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the tuple counts of new and rebuilt indexes in their DDL transaction.

use super::{Engine, RelationIdentity, StorageBackendError, StorageBackendResult};
use uqa_execution::maintenance::analyze::indexes::LocalSample;
use uqa_planner::cardinality::IndexColumnStatistics;
use uqa_storage::ValueIndexKey;

impl Engine {
    pub(super) fn record_built_index_statistics(
        &self,
        relation: &RelationIdentity,
    ) -> StorageBackendResult<()> {
        let registry = self.durable.catalog_indexes.snapshot();
        let indexes = uqa_execution::schema::indexes::registry::lifecycle::descendants(
            registry.as_ref(),
            relation,
        )?;
        for row in indexes {
            let definition = super::index_definition(&row)?;
            let binding = definition.catalog.as_ref().ok_or_else(|| {
                StorageBackendError::Other("built index has no catalog identity".into())
            })?;
            let name = &row.table_name;
            let state = self.try_table(name)?.ok_or_else(|| {
                StorageBackendError::Other(format!("index table `{name}` disappeared"))
            })?;
            let id = binding.identity.object_id;
            if state
                .column_stats
                .read()
                .index_statistics_for(&id)
                .is_some()
            {
                continue;
            }
            let table_rows = self
                .table_doc_count(name)
                .map_err(|error| StorageBackendError::backend("index table population", error))?;
            self.record_index_populations(name, &state, table_rows, Some(id))?;
        }
        Ok(())
    }

    pub(crate) fn record_rewritten_statistics(
        &self,
        name: &str,
        state: &crate::TableState,
        rows: u64,
    ) -> StorageBackendResult<()> {
        self.record_index_populations(name, state, rows, None)
    }

    /// A single build retains the other populations. A heap swap refreshes every local index, preserving the last sampled expression distributions.
    pub(crate) fn record_index_populations(
        &self,
        name: &str,
        state: &crate::TableState,
        table_rows: u64,
        built: Option<[u8; 16]>,
    ) -> StorageBackendResult<()> {
        let physical = self.physical_index_definitions()?;
        let reads = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("index statistics resources", error))?;
        let control = reads.production_control();
        let expressions = self
            .constraint_execution_context()
            .index_expressions()
            .with_control(control);
        self.session.record_catalog_tuple_write();
        let previous = state.column_stats.read().clone();
        let partitioned = state.hierarchy.read().partition_spec.is_some();
        let retained = previous
            .index_statistics()
            .filter(|(id, _)| built.is_some_and(|new| new != **id))
            .map(|(id, stats)| Ok((*id, stats.clone())));
        let measured = physical
            .analyze_indexes(name)
            .filter(|index| built.is_none_or(|new| new == index.identity()))
            .map(|index| {
                let id = index.identity();
                let rows = if partitioned {
                    0
                } else if let Some(key) = index.partial_key() {
                    let stored = state
                        .value_indexes
                        .read()
                        .get(&ValueIndexKey::Index(key.to_owned()))
                        .map(|index| index.physical_tuple_count(&reads))
                        .transpose()?;
                    if let Some(count) = stored {
                        u64::try_from(count).map_err(|_| {
                            uqa_sql::SQLError::Internal("index population exceeds bigint".into())
                        })?
                    } else {
                        let snapshot = state.document_store.read().snapshot().map_err(|error| {
                            uqa_execution::storage_errors::storage_error(
                                "partial index population",
                                &error,
                            )
                        })?;
                        index.matching_rows(LocalSample::All(&snapshot), expressions, &reads)?
                    }
                } else {
                    table_rows
                };
                let columns = previous
                    .index_statistics_for(&id)
                    .map(|stats| stats.columns.clone())
                    .unwrap_or_default();
                Ok((id, IndexColumnStatistics { rows, columns }))
            });
        let statistics = previous
            .clone()
            .with_index_statistics(retained.chain(measured), control)
            .map_err(|error| StorageBackendError::backend("index population", error))?;
        if let Some(catalog) = self
            .storage
            .catalog
            .as_deref()
            .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
        {
            Self::persist_statistics_extensions(catalog, name, state.object_id(), &statistics)?;
        }
        // Building the first index on an empty heap leaves its population unknown.
        if built.is_none()
            || table_rows > 0
            || state
                .statistics_maintenance
                .read()
                .relation_rows()
                .is_some()
        {
            self.record_relation_population(name, state, table_rows, &reads)?;
        }
        *state.column_stats.write() = statistics;
        Ok(())
    }
}
