//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the tuple counts of newly built local and partition indexes in their DDL transaction.

use super::{Engine, RelationIdentity, StorageBackendError, StorageBackendResult};
use uqa_execution::maintenance::analyze::indexes::LocalSample;
use uqa_planner::cardinality::IndexColumnStatistics;
use uqa_planner::ColumnStatistics;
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
        for row in indexes {
            let definition = super::index_definition(&row)?;
            let binding = definition.catalog.as_ref().ok_or_else(|| {
                StorageBackendError::Other("built index has no catalog identity".into())
            })?;
            let name = &row.table_name;
            let state = self.try_table(name)?.ok_or_else(|| {
                StorageBackendError::Other(format!("index table `{name}` disappeared"))
            })?;
            let previous = state.column_stats.read().clone();
            let id = binding.identity.object_id;
            if previous.index_statistics_for(&id).is_some() {
                continue;
            }
            let table_rows = self
                .table_doc_count(name)
                .map_err(|error| StorageBackendError::backend("index table population", error))?;
            let rows = if state.hierarchy.read().partition_spec.is_some() {
                0
            } else if definition.predicate.is_none() {
                table_rows
            } else {
                let stored = state
                    .value_indexes
                    .read()
                    .get(&ValueIndexKey::Index(binding.physical_key.clone()))
                    .map(|index| index.physical_tuple_count(&reads))
                    .transpose()
                    .map_err(|error| StorageBackendError::backend("index tuple count", error))?;
                if let Some(count) = stored {
                    u64::try_from(count).map_err(|_| {
                        StorageBackendError::Other("index population exceeds bigint".into())
                    })?
                } else {
                    let index = physical
                        .analyze_index(name, binding)
                        .ok_or_else(|| StorageBackendError::Other("missing bound index".into()))?;
                    let snapshot = state.document_store.read().snapshot()?;
                    index
                        .matching_rows(LocalSample::All(&snapshot), expressions, &reads)
                        .map_err(|error| {
                            StorageBackendError::backend("partial index population", error)
                        })?
                }
            };
            let new_index = IndexColumnStatistics {
                rows,
                columns: ColumnStatistics::default(),
            };
            let indexes = previous
                .index_statistics()
                .map(|(key, stats)| Ok((*key, stats.clone())))
                .chain(std::iter::once(Ok((id, new_index))));
            let statistics = previous
                .clone()
                .with_index_statistics(indexes, control)
                .map_err(|error| StorageBackendError::backend("index population", error))?;
            if let Some(catalog) = self
                .storage
                .catalog
                .as_deref()
                .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
            {
                Self::persist_statistics_extensions(catalog, name, state.object_id(), &statistics)?;
                let mut maintenance = crate::statistics::MaintenanceState::load_for(
                    catalog,
                    name,
                    state.object_id(),
                )?;
                maintenance.record_relation_rows(state.object_id(), table_rows);
                maintenance.save(catalog, name)?;
                *state.statistics_maintenance.write() = maintenance;
            } else {
                state
                    .statistics_maintenance
                    .write()
                    .record_relation_rows(state.object_id(), table_rows);
            }
            *state.column_stats.write() = statistics;
        }
        Ok(())
    }
}
