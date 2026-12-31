//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the tuple counts of new and rebuilt indexes in their DDL transaction.

use super::{Engine, StorageBackendError, StorageBackendResult};
use uqa_execution::maintenance::analyze::sample::AnalyzeSample;
use uqa_execution::schema::indexes::registry::BuiltIndex;
use uqa_planner::cardinality::IndexColumnStatistics;
use uqa_storage::ValueIndexKey;

impl Engine {
    pub(crate) fn record_built_index_statistics(
        &self,
        indexes: &[BuiltIndex<'_>],
    ) -> StorageBackendResult<()> {
        self.advance_command_visibility()
            .map_err(|error| StorageBackendError::backend("index statistics visibility", error))?;
        for &BuiltIndex {
            table: name,
            object_id: id,
        } in indexes
        {
            let state = self.try_table(name)?.ok_or_else(|| {
                StorageBackendError::Other(format!("index table `{name}` disappeared"))
            })?;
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
        let attributes = state.columns.snapshot();
        let retired = if !partitioned
            && physical
                .built_indexes(name, built)
                .any(|index| index.heap_key(&attributes).is_some())
        {
            self.heap_retirement_count(state, &reads)?
        } else {
            0
        };
        let measured = physical.built_indexes(name, built).map(|index| {
            let id = index.identity();
            let rows = if partitioned {
                0
            } else {
                built_index_rows(&index, state, table_rows, expressions, &reads)?
            };
            let columns = previous
                .index_statistics_for(&id)
                .map(|stats| stats.columns.clone())
                .unwrap_or_default();
            let btree = index
                .heap_key(&attributes)
                .filter(|_| !partitioned)
                .map(|(key, fill)| {
                    uqa_planner::cardinality::BTreeSample::sample(
                        key, fill, &previous, rows, retired, None,
                    )
                })
                .transpose()?;
            Ok((
                id,
                IndexColumnStatistics {
                    rows,
                    btree,
                    columns,
                },
            ))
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
            self.record_relation_population(name, state, table_rows, None, &reads)?;
        }
        *state.column_stats.write() = statistics;
        Ok(())
    }
}

/// Ordinary indexes cover the entire heap. A partial index can use its
/// stored population or evaluate its predicate on the retained snapshot.
fn built_index_rows(
    index: &uqa_execution::maintenance::analyze::indexes::AnalyzeIndex<'_>,
    state: &crate::TableState,
    table_rows: u64,
    expressions: uqa_execution::mutation::constraints::index_keys::IndexExpressionContext<'_>,
    reads: &uqa_storage::read_control::StorageReadControl,
) -> Result<u64, uqa_sql::SQLError> {
    let Some(key) = index.partial_key() else {
        return Ok(table_rows);
    };
    let stored = state
        .value_indexes
        .read()
        .get(&ValueIndexKey::Index(key.to_owned()))
        .map(|index| index.physical_tuple_count(reads))
        .transpose()?;
    if let Some(count) = stored {
        u64::try_from(count)
            .map_err(|_| uqa_sql::SQLError::Internal("index population exceeds bigint".into()))
    } else {
        let snapshot = state.document_store.read().snapshot().map_err(|error| {
            uqa_execution::storage_errors::storage_error("partial index population", &error)
        })?;
        index.matching_rows(
            AnalyzeSample::All(std::slice::from_ref(&snapshot)),
            expressions,
            reads,
        )
    }
}
