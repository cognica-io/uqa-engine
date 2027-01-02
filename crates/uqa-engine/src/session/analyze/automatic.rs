//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the analysis relation lock through read sampling, validation and short physical publication.

mod sampling;
#[cfg(test)]
mod tests;

use super::{AnalyzeCommand, AnalyzeScan, Phase};
pub(super) use sampling::collect_sample;
use uqa_sql::catalog::table_definition::SharedTableDefinition;

use uqa_sql::ast::{ColumnDef, ColumnType};
use uqa_storage::{StorageBackendError, StorageBackendResult};

use crate::statistics::{now_ms, MaintenanceState};
use crate::Engine;

/// The data generation of each table a sample read, in scan order.
pub(super) type DataGenerations = Vec<(String, Option<u64>)>;

struct AutomaticAnalysis {
    policy: uqa_storage::statistics_maintenance::AnalyzePolicy,
    object_id: [u8; 16],
    maintenance: MaintenanceState,
    columns: SharedTableDefinition<Vec<ColumnDef>>,
    /// Catalog and statistics identities are independent of ordinary row writes.
    publication: Option<(u64, u64, Option<u64>)>,
    /// The data generation of every table the sample read, where the provider reports generations. A committed row write advances its table's generation, whether or not it rewrote the maintenance record.
    data_generations: Option<DataGenerations>,
    /// The commit sequence the sample read at, where commits are numbered.
    sampled_at: Option<u64>,
    row_count: u64,
    local_rows: Option<u64>,
    report: Option<super::MaintenanceReport>,
    statistics: uqa_planner::ColumnStatistics,
    extended: Option<uqa_execution::catalog::statistics::analyze::ExtendedAnalysis>,
}

fn automatic_column(ty: &ColumnType) -> bool {
    !matches!(
        uqa_sql::catalog::domain::underlying_type(ty),
        ColumnType::Bytea
            | ColumnType::Vector(_)
            | ColumnType::Tensor(_)
            | ColumnType::JSON
            | ColumnType::JSONB
            | ColumnType::Array(_)
            | ColumnType::AnyArray
            | ColumnType::Record
    )
}

impl Engine {
    pub(crate) fn run_automatic_analyze(&self, name: &str) -> StorageBackendResult<bool> {
        let _statement = self.lock_statement_gate();
        let Some(backend) = self.storage.backend.as_ref() else {
            return Ok(false);
        };
        let mut published = None;
        let analyzed = self.with_storage_maintenance_scope(|engine| {
            let Some(target) = uqa_execution::maintenance::analyze::prepare_optional_target(
                &engine.analyze_execution_context(false),
                name,
            )
            .map_err(|error| StorageBackendError::backend("automatic ANALYZE locking", error))?
            else {
                return Ok(false);
            };
            Ok(engine
                .with_automatic_sample(&target.name, |analysis| {
                    let single_table = analysis.extended.is_none();
                    let applied = engine.publish_automatic_analysis(&target.name, analysis)?;
                    if applied && single_table {
                        published = Some(target.clone());
                    }
                    Ok(applied)
                })?
                .unwrap_or(false))
        })?;
        // A nested analysis has no receipt of its own. Extended statistics
        // can also change registries outside the target table.
        if let Some(target) = published.filter(|_| self.transaction_depth() == 0) {
            if let Ok(Some(commit)) = backend.committed_data_revision() {
                *self.statistics.publication.lock() =
                    Some(crate::statistics::StatisticsPublication { target, commit });
            }
        }
        Ok(analyzed)
    }

    #[cfg(test)]
    fn collect_automatic_analysis(
        &self,
        name: &str,
    ) -> StorageBackendResult<Option<AutomaticAnalysis>> {
        self.with_automatic_sample(name, Ok)
    }

    fn with_automatic_sample<R>(
        &self,
        name: &str,
        consume: impl FnOnce(AutomaticAnalysis) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<Option<R>> {
        let Some(table) = self.try_table(name)? else {
            return Ok(None);
        };
        let Some(catalog) = self.storage.catalog.as_deref() else {
            return Ok(None);
        };
        let maintenance = MaintenanceState::load_for(catalog, name, table.object_id())?;
        let missing = maintenance.missing(table.column_stats.read().is_empty());
        let policy = table.analyze_policy();
        if !maintenance.due_with(
            policy,
            missing,
            crate::statistics::value_size::FORMAT_VERSION,
        ) {
            return Ok(None);
        }
        let retained = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("automatic ANALYZE resources", error))?;
        let command = AnalyzeCommand::begin(self, &table, &retained);
        let definitions = table.columns.snapshot();
        let columns = definitions
            .iter()
            .filter(|column| {
                automatic_column(&column.ty) && uqa_sql::maintenance::analyze_stored_column(column)
            })
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        // Both are read before the sample: a write that commits in between advances a generation past the recorded one, and the sample reads at the recorded sequence or a later one.
        let data_generations = self.sampled_data_generations(name, true)?;
        let publication = self.statistics_publication_identity(name)?;
        let sampled_at = self.statistics_sample_sequence();
        let members = self
            .hierarchy_scan_tables(name, true)
            .map_err(|error| StorageBackendError::backend("automatic ANALYZE sources", error))?;
        let super::AnalyzedTable {
            statistics,
            rows: row_count,
            local_rows,
            extended,
            maintenance: report,
        } = self.collect_table_analyze_statistics(
            name,
            &members,
            &columns,
            retained.production_control(),
            AnalyzeScan::Automatic(&command),
        )?;
        command.phase(Phase::Finalize);
        consume(AutomaticAnalysis {
            policy,
            object_id: table.object_id(),
            maintenance,
            columns: definitions,
            publication,
            data_generations,
            sampled_at,
            row_count,
            local_rows,
            report,
            statistics,
            extended,
        })
        .map(Some)
    }

    fn statistics_publication_identity(
        &self,
        name: &str,
    ) -> StorageBackendResult<Option<(u64, u64, Option<u64>)>> {
        let Some(catalog) = self.storage.catalog.as_deref() else {
            return Ok(None);
        };
        Ok(catalog.cache_revisions()?.map(|revisions| {
            (
                revisions.table_catalog,
                revisions.storage_schema,
                revisions.column_statistics.get(name).copied(),
            )
        }))
    }

    /// The data generations of the tables an analysis of `name` samples, or `None` when the provider reports no generations and every commit rewrites the maintenance record instead.
    pub(super) fn sampled_data_generations(
        &self,
        name: &str,
        include_descendants: bool,
    ) -> StorageBackendResult<Option<DataGenerations>> {
        let Some(catalog) = self.storage.catalog.as_deref() else {
            return Ok(None);
        };
        let Some(revisions) = catalog.cache_revisions()? else {
            return Ok(None);
        };
        let members = if include_descendants {
            self.hierarchy_scan_tables(name, true)
                .map_err(|error| StorageBackendError::Other(error.to_string()))?
        } else {
            vec![name.to_owned()]
        };
        Ok(Some(
            members
                .into_iter()
                .map(|member| {
                    let generation = revisions.table_data.get(&member).copied();
                    (member, generation)
                })
                .collect(),
        ))
    }

    fn publish_automatic_analysis(
        &self,
        name: &str,
        analysis: AutomaticAnalysis,
    ) -> StorageBackendResult<bool> {
        self.with_storage_maintenance_scope(|engine| {
            let Some(target) = uqa_execution::maintenance::analyze::prepare_optional_target(
                &engine.analyze_execution_context(false),
                name,
            )
            .map_err(|error| StorageBackendError::backend("automatic ANALYZE locking", error))?
            else {
                return Ok(false);
            };
            if target.object_id != analysis.object_id {
                return Ok(false);
            }
            let name = target.name.as_str();
            if !engine.try_prepare_storage_maintenance_writer()? {
                return Ok(false);
            }
            let Some(table) = engine.try_table(name)? else {
                return Ok(false);
            };
            let Some(catalog) = engine.storage.catalog.as_deref() else {
                return Ok(false);
            };
            let current = MaintenanceState::load_for(catalog, name, table.object_id())?;
            let columns = table.columns.snapshot();
            let same_columns = columns.len() == analysis.columns.len()
                && columns.iter().zip(analysis.columns.iter()).all(|(a, b)| {
                    a.object_id == b.object_id
                        && a.attribute_number == b.attribute_number
                        && a.statistics_target == b.statistics_target
                        && a.name == b.name
                        && a.ty == b.ty
                        && a.generated.as_ref().map(|value| &value.kind)
                            == b.generated.as_ref().map(|value| &value.kind)
                });
            // Row writes may continue while a sample is collected. A schema
            // replacement or a newer ANALYZE still invalidates its publication.
            if table.object_id() != analysis.object_id
                || engine.statistics_publication_identity(name)? != analysis.publication
                || !current.same_analysis(&analysis.maintenance)
                || table.analyze_policy() != analysis.policy
                || !same_columns
            {
                return Ok(false);
            }
            let data_changed =
                engine.sampled_data_generations(name, true)? != analysis.data_generations;
            let mut published = analysis.maintenance.clone();
            published.analyzed(
                table.object_id(),
                analysis.row_count,
                crate::statistics::value_size::FORMAT_VERSION,
                analysis.sampled_at,
            )?;
            let retained = engine.query_retention_control().map_err(|error| {
                StorageBackendError::backend("automatic ANALYZE resources", error)
            })?;
            let control = uqa_core::memory::ProductionControl::new(
                retained.memory(),
                retained.cancellation(),
                &engine.runtime.cancellation,
            );
            let merged_statistics =
                super::partial_statistics(&table, analysis.statistics, control)?;
            if let Some(rows) = analysis.local_rows {
                engine.record_local_heap(&mut published, &table, &merged_statistics, rows, None)?;
            }
            let Some(published) =
                published.merge_sample(&analysis.maintenance, &current, data_changed, now_ms())?
            else {
                return Ok(false);
            };
            Self::persist_column_stats_rows(catalog, name, table.object_id(), &merged_statistics)?;
            published.save(catalog, name)?;
            engine.publish_extended(analysis.extended)?;
            engine.retain_statistics_sample(table.object_id(), analysis.data_generations);
            *table.column_stats.write() = merged_statistics;
            *table.column_stats_loaded.write() = true;
            *table.column_stats_dirty.write() = published.dirty();
            engine.publish_analyzed_statistics(
                name,
                &table,
                published,
                analysis.local_rows.is_some(),
                &retained,
            )?;
            engine.note_table_data_changed();
            engine.publish_maintenance_report(&table, analysis.report);
            Ok(true)
        })
    }
}
