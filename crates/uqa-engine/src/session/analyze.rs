//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column-statistics collection, persistence, and lazy refresh.

mod automatic;
mod extended;
mod indexes;
mod progress;
#[cfg(test)]
mod tests;

use super::analyze_helpers::ColumnAnalyzeValues;
use super::{
    collect_analyze_values, Arc, BTreeMap, CatalogFacade, ColumnStatsInput, Engine,
    StorageBackendError, StorageBackendResult, TableState,
};
use extended::AnalyzePopulation;
use indexes::LocalIndexes;
use progress::AnalyzeCommand;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_execution::cumulative::relations::{MaintenanceAction, MaintenanceReport};
use uqa_execution::maintenance::analyze::values::{collect_relations, AnalyzeSource};
use uqa_execution::{
    catalog::statistics::{analyze::ExtendedAnalysis, StatisticsPublication},
    maintenance::analyze::sample::AnalyzeSample,
};
use uqa_planner::ColumnStatistics;
use uqa_sql::catalog::backend_progress::analyze::Phase;

#[derive(Debug)]
struct AnalyzedTable {
    statistics: ColumnStatistics,
    rows: u64,
    extended: Option<ExtendedAnalysis>,
    maintenance: Option<MaintenanceReport>,
}

#[derive(Clone, Copy)]
enum AnalyzeScan<'a> {
    Lazy,
    Explicit {
        command: &'a AnalyzeCommand<'a>,
        all_columns: bool,
    },
    Automatic(&'a AnalyzeCommand<'a>),
}

impl<'a> AnalyzeScan<'a> {
    fn command(self) -> Option<&'a AnalyzeCommand<'a>> {
        match self {
            Self::Lazy => None,
            Self::Explicit { command, .. } | Self::Automatic(command) => Some(command),
        }
    }

    fn maintenance(
        self,
        engine: &Engine,
        table: &TableState,
        rows: u64,
    ) -> StorageBackendResult<Option<MaintenanceReport>> {
        let (command, action) = match self {
            Self::Lazy => return Ok(None),
            Self::Explicit {
                command,
                all_columns,
            } => (command, MaintenanceAction::Analyze { all_columns }),
            Self::Automatic(command) => (command, MaintenanceAction::AutomaticAnalyze),
        };
        if !engine.session.track_counts() {
            return Ok(None);
        }
        let dead = engine.heap_retirement_count(table, command.reads)?;
        MaintenanceReport::new(command.started, action, rows, dead).map(Some)
    }

    fn collect_index_expressions(self) -> bool {
        match self {
            Self::Explicit { all_columns, .. } => all_columns,
            Self::Automatic(_) => true,
            Self::Lazy => false,
        }
    }

    /// The explicit command writes its sample in this transaction. The automatic worker
    /// admits its writer separately when it checks and publishes the captured generation.
    fn prepare_writer(self, engine: &Engine) -> StorageBackendResult<()> {
        if matches!(self, Self::Explicit { .. }) {
            engine.prepare_storage_maintenance_writer()?;
        }
        Ok(())
    }
}

struct HierarchyAnalyzeInputs {
    row_count: u64,
    estimated_population: Option<u64>,
    values: BTreeMap<String, ColumnAnalyzeValues>,
    null_counts: BTreeMap<String, u64>,
}

fn build_analyze_stats(
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    inputs: HierarchyAnalyzeInputs,
) -> StorageBackendResult<BTreeMap<String, uqa_planner::ColumnStats>> {
    let HierarchyAnalyzeInputs {
        row_count,
        estimated_population,
        values: mut column_values,
        null_counts: mut column_nulls,
    } = inputs;
    let mut sorted_columns = Vec::with_capacity(columns.len());
    let mut counts = Vec::with_capacity(columns.len());
    for (idx, column) in columns.iter().enumerate() {
        let mut values = column_values.remove(column).ok_or_else(|| {
            StorageBackendError::Other(format!(
                "ANALYZE lost the value buffer for column `{column}`"
            ))
        })?;
        let null_count = column_nulls.remove(column).ok_or_else(|| {
            StorageBackendError::Other(format!(
                "ANALYZE lost the null counter for column `{column}`"
            ))
        })?;
        values.retained.sort();
        let ty = column_types.get(idx).and_then(Option::as_ref);
        let ordered = ty.is_none_or(uqa_sql::catalog::pg_type_supports_scalar_histogram);
        let comparable = values
            .retained
            .iter()
            .filter(|value| uqa_sql::catalog::is_histogram_comparable_value(value, ordered))
            .count() as u64;
        let fixed_width = ty.and_then(uqa_sql::catalog::pg_fixed_type_width);
        counts.push(uqa_planner::cardinality::analyze::ColumnObservationCounts {
            nulls: null_count,
            omitted: values.omitted,
            comparable,
            total_width: Some(values.total_width),
            fixed_width,
            estimated_population,
            ordered,
        });
        sorted_columns.push(values.retained);
    }
    let make_pass = || {
        sorted_columns
            .iter()
            .enumerate()
            .flat_map(|(idx, values)| values.iter().cloned().map(move |value| Ok((idx, value))))
    };
    let collected = uqa_planner::cardinality::analyze::collect_statistics_with_passes(
        row_count,
        &counts,
        make_pass(),
        || Ok(make_pass()),
        crate::statistics::value_size::HISTOGRAM_VALUES,
        crate::statistics::value_size::MCV_VALUES,
    )
    .map_err(|error| StorageBackendError::backend("ANALYZE distributions", error))?;
    Ok(columns.iter().cloned().zip(collected).collect())
}

/// When the lazy statistics of a memory-only table are collected again after writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatisticsRefresh {
    /// An explicit statistics request reports the current rows.
    Current,
    /// Planning keeps its estimates until enough rows changed, as autovacuum decides for `PostgreSQL`, so a write is not followed by a full ANALYZE of its table.
    Maintained,
}

impl Engine {
    /// Refresh per-column statistics for one table, or every table when
    /// `table` is `None`. The analysis scans each document and collects per-
    /// column distinct count / null count / min / max / equi-depth
    /// histogram (100 buckets) / MCV list (top 10 above-average
    /// frequency), and stores the result on the per-table state so the
    /// cardinality estimator can read it on subsequent queries.
    pub fn run_analyze(&self, table: Option<&str>) -> StorageBackendResult<()> {
        self.with_storage_maintenance_scope(|engine| {
            use uqa_execution::maintenance::analyze::{
                prepare_requested_target, prepare_targets, run_locked_targets,
            };
            let context = engine.analyze_execution_context(false);
            let locking = |error| StorageBackendError::backend("ANALYZE locking", error);
            if let Some(name) = table {
                if let Some(target) = prepare_requested_target(&context, name).map_err(locking)? {
                    engine.analyze_locked_table(&target.name, None)?;
                }
                return Ok(());
            }
            // The Rust database-wide operation publishes in one transaction. Acquire all logical
            // locks before its first table can become the serialized provider's writer.
            let targets = prepare_targets(&context, None).map_err(locking)?;
            run_locked_targets(&targets, |name| engine.analyze_locked_table(name, None))
        })
    }

    pub(crate) fn run_analyze_target(
        &self,
        target: uqa_execution::maintenance::analyze::SelectedAnalyzeTarget,
        columns: &[String],
        request: uqa_sql::maintenance::MaintenanceRequest,
    ) -> StorageBackendResult<()> {
        self.with_storage_maintenance_scope(|engine| {
            let selected = uqa_execution::maintenance::analyze::admit_target(
                &engine.analyze_execution_context(true),
                target,
                request,
                crate::row_locks::RelationLockMode::ShareUpdateExclusive,
            )
            .map_err(|error| StorageBackendError::backend("ANALYZE locking", error))?;
            if let Some(target) = selected {
                engine
                    .analyze_locked_table(&target.name, (!columns.is_empty()).then_some(columns))?;
            }
            Ok(())
        })
    }

    fn analyze_locked_table(
        &self,
        name: &str,
        columns: Option<&[String]>,
    ) -> StorageBackendResult<()> {
        let table = self.try_table(name)?.ok_or_else(|| {
            StorageBackendError::Other(format!("locked ANALYZE target `{name}` does not exist"))
        })?;
        self.analyze_table(name, &table, true, columns)?;
        self.note_table_data_changed();
        Ok(())
    }

    /// Record a change whose effect on the stored documents its caller does not know, such as a schema rewrite or a truncation.
    pub(crate) fn mark_column_stats_dirty(
        &self,
        canonical_table_name: &str,
        table: &Arc<TableState>,
    ) -> StorageBackendResult<()> {
        self.mark_column_stats_dirty_by_count(canonical_table_name, table, 1)
    }

    pub(crate) fn mark_column_stats_dirty_by_count(
        &self,
        canonical_table_name: &str,
        table: &Arc<TableState>,
        count: u64,
    ) -> StorageBackendResult<()> {
        self.record_table_change(canonical_table_name, table, count, None)
    }

    /// Record one row write, which changes the stored documents of its own table alone and by a known amount.
    pub(crate) fn mark_row_write(
        &self,
        canonical_table_name: &str,
        table: &Arc<TableState>,
        documents: crate::table_storage::DocumentCountChange,
    ) -> StorageBackendResult<()> {
        self.record_table_change(canonical_table_name, table, 1, Some(documents))
    }

    fn record_table_change(
        &self,
        canonical_table_name: &str,
        table: &Arc<TableState>,
        count: u64,
        documents: Option<crate::table_storage::DocumentCountChange>,
    ) -> StorageBackendResult<()> {
        let ancestors = self
            .hierarchy_ancestor_tables(canonical_table_name)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        for name in ancestors {
            let written = name == canonical_table_name;
            let state = if written {
                Arc::clone(table)
            } else {
                self.try_table(&name)?.ok_or_else(|| {
                    StorageBackendError::Other(format!(
                        "statistics ancestor table `{name}` does not exist"
                    ))
                })?
            };
            // Estimates remain useful while a replacement is pending. Track
            // changes transactionally instead of deleting durable statistics.
            self.record_statistics_change(&name, &state, count)?;
            match documents {
                Some(change) if written => state.apply_document_count_change(change),
                // An ancestor stores its own documents, which a row write below it leaves alone.
                Some(_) => {}
                None => state.discard_document_count(),
            }
            *state.column_stats_dirty.write() = true;
        }
        self.note_table_data_changed();
        Ok(())
    }

    pub(super) fn publish_maintenance_report(
        &self,
        table: &TableState,
        report: Option<MaintenanceReport>,
    ) {
        if let Some(report) = report {
            let oid = table.relation_oids().relation;
            self.session.cumulative.report_maintenance(
                &self.statistics.cumulative,
                oid,
                table.object_id(),
                report,
                self.session.active_tuples(oid),
            );
        }
    }

    fn analyze_table(
        &self,
        canonical_table_name: &str,
        t: &Arc<TableState>,
        persist: bool,
        requested_columns: Option<&[String]>,
    ) -> StorageBackendResult<()> {
        let retained = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("ANALYZE resources", error))?;
        let command = persist.then(|| AnalyzeCommand::begin(self, t, &retained));
        let control = ProductionControl::new(
            retained.memory(),
            retained.cancellation(),
            &self.runtime.cancellation,
        );
        let columns = uqa_sql::maintenance::select_analyze_columns(
            canonical_table_name,
            &t.columns.snapshot(),
            requested_columns,
            control,
        )
        .map_err(|error| StorageBackendError::backend("ANALYZE column selection", error))?;
        let all_members = self
            .hierarchy_scan_tables(canonical_table_name, true)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        let sampled_generations =
            if persist && t.persistence != uqa_sql::ast::RelationPersistence::Temporary {
                self.sampled_data_generations(canonical_table_name, true)?
            } else {
                None
            };
        // Read before the sample, which reads at this sequence or a later one.
        let sampled_at = self.statistics_sample_sequence();
        let AnalyzedTable {
            statistics: stats_out,
            rows: row_count,
            extended,
            maintenance: report,
        } = self.collect_table_analyze_statistics(
            canonical_table_name,
            &all_members,
            &columns,
            control,
            command
                .as_ref()
                .map_or(AnalyzeScan::Lazy, |command| AnalyzeScan::Explicit {
                    command,
                    all_columns: requested_columns.is_none(),
                }),
        )?;

        if let Some(command) = &command {
            command.phase(Phase::Finalize);
        }
        let stats_out = if requested_columns.is_some() {
            t.column_stats
                .read()
                .with_replacements(&stats_out, control)
                .map_err(|error| StorageBackendError::backend("ANALYZE partial statistics", error))?
                .with_indexes_from(&stats_out)
        } else {
            stats_out
        };
        let catalog =
            self.storage.catalog.as_deref().filter(|_| {
                persist && t.persistence != uqa_sql::ast::RelationPersistence::Temporary
            });
        let mut maintenance = if let Some(catalog) = catalog {
            Self::persist_column_stats_rows(
                catalog,
                canonical_table_name,
                t.object_id(),
                &stats_out,
            )?;
            crate::statistics::MaintenanceState::load_for(
                catalog,
                canonical_table_name,
                t.object_id(),
            )?
        } else {
            t.statistics_maintenance.read().clone()
        };
        maintenance.analyzed(
            t.object_id(),
            row_count,
            crate::statistics::value_size::FORMAT_VERSION,
            catalog.and(sampled_at),
        )?;
        if persist {
            let pages = self.heap_population_pages(t, &retained)?;
            maintenance.record_relation_size(t.object_id(), row_count, pages);
        }
        if let Some(catalog) = catalog {
            maintenance.save(catalog, canonical_table_name)?;
        }
        self.publish_extended(extended)?;
        *t.column_stats.write() = stats_out;
        *t.column_stats_loaded.write() = true;
        *t.column_stats_dirty.write() = false;
        *t.statistics_maintenance.write() = maintenance;
        self.clear_pending_statistics_changes(canonical_table_name, t.object_id());
        self.retain_statistics_sample(canonical_table_name, t.object_id(), sampled_generations);
        self.publish_maintenance_report(t, report);
        Ok(())
    }

    fn resolve_column_types(
        table: Option<&Arc<TableState>>,
        columns: &[String],
    ) -> Vec<Option<uqa_sql::ast::ColumnType>> {
        let Some(table) = table else {
            return vec![None; columns.len()];
        };
        let available = table.columns.snapshot();
        columns
            .iter()
            .map(|name| {
                available
                    .iter()
                    .find(|column| &column.name == name)
                    .map(|column| column.ty.clone())
            })
            .collect()
    }

    fn collect_table_analyze_statistics(
        &self,
        canonical_table_name: &str,
        all_members: &[String],
        columns: &[String],
        control: ProductionControl<'_>,
        scan: AnalyzeScan<'_>,
    ) -> StorageBackendResult<AnalyzedTable> {
        let command = scan.command();
        let table = self.try_table(canonical_table_name)?.ok_or_else(|| {
            StorageBackendError::Other(format!(
                "ANALYZE target `{canonical_table_name}` does not exist"
            ))
        })?;
        let mut extended = command
            .map(|_| {
                ExtendedAnalysis::new(table.relation_oids().relation, self.statistics_objects())
            })
            .filter(ExtendedAnalysis::has_targets);
        let column_types = Self::resolve_column_types(Some(&table), columns);
        let previous = table.column_stats.read().clone();
        let partitioned = table.hierarchy.read().partition_spec.is_some();
        let inherited = partitioned || all_members.len() > 1;
        let indexes = command
            .filter(|_| !partitioned)
            .map(|command| LocalIndexes {
                table: canonical_table_name,
                previous: &previous,
                collect_expressions: scan.collect_index_expressions(),
                reads: command.reads,
            });
        let local = if partitioned {
            None
        } else {
            if let Some(command) = command {
                if !inherited {
                    scan.prepare_writer(self)?;
                }
                command.phase(Phase::AcquireSampleRows);
            }
            Some(self.collect_members_analyze_statistics(
                std::slice::from_ref(&table),
                columns,
                &column_types,
                control,
                scan,
                AnalyzePopulation {
                    table: canonical_table_name,
                    inherited: false,
                    indexes,
                    extended: extended.as_mut(),
                },
            )?)
        };
        let descendants = if inherited {
            let locked;
            let names = if let Some(command) = command {
                locked = command.inherited_members(canonical_table_name)?;
                scan.prepare_writer(self)?;
                locked.as_slice()
            } else {
                all_members
            };
            let sources = self.analyze_inherited_heaps(names, control)?;
            if let Some(command) = command {
                command.children(sources.len())?;
            }
            Some(self.collect_members_analyze_statistics(
                &sources,
                columns,
                &column_types,
                control,
                scan,
                AnalyzePopulation {
                    table: canonical_table_name,
                    inherited: true,
                    indexes: None,
                    extended: extended.as_mut(),
                },
            )?)
        } else {
            None
        };
        let (population, rows) = descendants
            .as_ref()
            .or(local.as_ref())
            .expect("ANALYZE sampled a local or inherited population");
        let heap = local.as_ref().map(|(stats, _)| stats);
        let tagged = population
            .with_population_metadata(
                inherited,
                if inherited { heap } else { None },
                Some(&previous),
                control,
            )
            .map_err(|error| {
                StorageBackendError::backend("ANALYZE population statistics", error)
            })?;
        let index_source = heap.filter(|_| indexes.is_some()).unwrap_or(&previous);
        let live = local.as_ref().map_or(*rows, |(_, count)| *count);
        Ok(AnalyzedTable {
            statistics: tagged.with_indexes_from(index_source),
            rows: *rows,
            extended,
            maintenance: scan.maintenance(self, &table, live)?,
        })
    }

    fn analyze_inherited_heaps<'a>(
        &self,
        names: &[String],
        control: ProductionControl<'a>,
    ) -> StorageBackendResult<ProductionVec<'a, Arc<TableState>>> {
        let mut sources = ProductionVec::new(control);
        for name in names {
            let member = self.try_table(name)?.ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "ANALYZE hierarchy member `{name}` does not exist"
                ))
            })?;
            if member.hierarchy.read().partition_spec.is_none() {
                control
                    .finish(member, control.empty_reservation())
                    .and_then(|member| sources.push_produced(member))
                    .map_err(|error| {
                        StorageBackendError::backend(
                            "ANALYZE relation sources",
                            uqa_sql::SQLError::from(error),
                        )
                    })?;
            }
        }
        Ok(sources)
    }

    fn collect_members_analyze_statistics(
        &self,
        members: &[Arc<TableState>],
        columns: &[String],
        column_types: &[Option<uqa_sql::ast::ColumnType>],
        control: ProductionControl<'_>,
        scan: AnalyzeScan<'_>,
        population: AnalyzePopulation<'_>,
    ) -> StorageBackendResult<(ColumnStatistics, u64)> {
        control.check().map_err(|error| {
            StorageBackendError::backend("ANALYZE resources", uqa_sql::SQLError::from(error))
        })?;
        let command = scan.command();
        let retain_snapshots = !matches!(scan, AnalyzeScan::Automatic(_))
            && (population.indexes.is_some() || population.extended.is_some());
        let mut snapshots = ProductionVec::new(control);
        let inherited = population.inherited;
        let sources = members.iter().map(|member| {
            let source = if let Some(command) = command {
                command.source(member, inherited)?
            } else {
                AnalyzeSource {
                    store: member.document_store.read().snapshot()?,
                    sample: None,
                }
            };
            if retain_snapshots {
                control
                    .finish(Arc::clone(&source.store), control.empty_reservation())
                    .and_then(|store| snapshots.push_produced(store))
                    .map_err(|error| {
                        StorageBackendError::backend(
                            "ANALYZE snapshot list",
                            uqa_sql::SQLError::from(error),
                        )
                    })?;
            }
            Ok(source)
        });
        if let AnalyzeScan::Automatic(command) = scan {
            return automatic::collect_sample(
                self,
                sources,
                columns,
                column_types,
                control,
                command,
                population,
            );
        }
        let workspace = self
            .work_mem_bytes()
            .map_err(|error| StorageBackendError::backend("ANALYZE workspace", error))?;
        let inputs = collect_relations(
            sources,
            columns,
            column_types,
            workspace,
            &self.runtime.cancellation,
            control,
            crate::statistics::value_size::accepts,
        )
        .map_err(|error| StorageBackendError::backend("ANALYZE value collection", error))?;
        if let Some(command) = command {
            command.phase(Phase::ComputeStatistics);
        }
        let stats =
            Self::compile_analyze_observations(&inputs, columns, column_types, None, control)?;
        let rows = inputs.row_count;
        let sample = AnalyzeSample::All(&snapshots);
        let stats = if let Some(indexes) = population.indexes {
            self.analyze_index_statistics(stats, indexes, sample, rows, rows, workspace)?
        } else {
            stats
        };
        if let Some(command) = command {
            population.collect_extended(self, command, columns, sample, rows)?;
        }
        Ok((stats, rows))
    }

    fn compile_analyze_observations(
        inputs: &uqa_execution::maintenance::analyze::values::AnalyzeObservations,
        columns: &[String],
        column_types: &[Option<uqa_sql::ast::ColumnType>],
        estimated_population: Option<u64>,
        control: ProductionControl<'_>,
    ) -> StorageBackendResult<ColumnStatistics> {
        let counts = columns
            .iter()
            .zip(&inputs.counts)
            .enumerate()
            .map(|(idx, (name, count))| {
                let ty = column_types.get(idx).and_then(Option::as_ref);
                let fixed_width = ty.and_then(uqa_sql::catalog::pg_fixed_type_width);
                let ordered = ty.is_none_or(uqa_sql::catalog::pg_type_supports_scalar_histogram);
                (
                    name.as_str(),
                    uqa_planner::cardinality::analyze::ColumnObservationCounts {
                        nulls: count.nulls,
                        omitted: count.omitted,
                        comparable: count.comparable,
                        total_width: Some(count.total_width),
                        fixed_width,
                        estimated_population,
                        ordered,
                    },
                )
            });
        let first_pass = inputs
            .replay()
            .map_err(|error| StorageBackendError::backend("ANALYZE sorted replay", error))?;
        let stats = uqa_planner::cardinality::analyze::collect_named_statistics_with_passes(
            inputs.row_count,
            counts,
            first_pass,
            || inputs.replay(),
            crate::statistics::value_size::HISTOGRAM_VALUES,
            crate::statistics::value_size::MCV_VALUES,
            control,
        )
        .map_err(|error| StorageBackendError::backend("ANALYZE distributions", error))?;
        Ok(stats)
    }

    pub(crate) fn persist_column_stats_rows(
        catalog: &dyn CatalogFacade,
        table_name: &str,
        object_id: [u8; 16],
        stats: &ColumnStatistics,
    ) -> StorageBackendResult<()> {
        struct EncodedColumnStats {
            column_name: String,
            distinct_count: i64,
            null_count: i64,
            min_json: Option<String>,
            max_json: Option<String>,
            row_count: i64,
            histogram_json: String,
            mcv_values_json: String,
            mcv_frequencies_json: String,
        }

        let mut encoded = Vec::with_capacity(stats.len());
        for (col_name, cs) in stats.iter() {
            let min_json = cs
                .min_value
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let max_json = cs
                .max_value
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let histogram_json = serde_json::to_string(&cs.histogram)?;
            let mcv_values_json = serde_json::to_string(&cs.mcv_values)?;
            let mcv_frequencies_json = serde_json::to_string(&cs.mcv_frequencies)?;
            encoded.push(EncodedColumnStats {
                column_name: col_name.clone(),
                distinct_count: Self::u64_to_i64("distinct count", cs.distinct_count)?,
                null_count: Self::u64_to_i64("null count", cs.null_count)?,
                min_json,
                max_json,
                row_count: Self::u64_to_i64("row count", cs.row_count)?,
                histogram_json,
                mcv_values_json,
                mcv_frequencies_json,
            });
        }
        let rows = encoded
            .iter()
            .map(|stats| ColumnStatsInput {
                table_name,
                column_name: &stats.column_name,
                distinct_count: stats.distinct_count,
                null_count: stats.null_count,
                min_value: stats.min_json.as_deref(),
                max_value: stats.max_json.as_deref(),
                row_count: stats.row_count,
                histogram_json: &stats.histogram_json,
                mcv_values_json: &stats.mcv_values_json,
                mcv_frequencies_json: &stats.mcv_frequencies_json,
            })
            .collect::<Vec<_>>();
        catalog.replace_column_stats(table_name, &rows)?;
        Self::persist_statistics_extensions(catalog, table_name, object_id, stats)
    }

    pub(crate) fn persist_statistics_extensions(
        catalog: &dyn CatalogFacade,
        table_name: &str,
        object_id: [u8; 16],
        stats: &ColumnStatistics,
    ) -> StorageBackendResult<()> {
        let ext_key = uqa_planner::stored_column_statistics::extensions_metadata_key(table_name);
        if let Some(ext_json) =
            uqa_planner::stored_column_statistics::encode_table_extensions(object_id, stats)?
        {
            catalog.set_metadata(&ext_key, &ext_json)?;
        } else {
            catalog.delete_metadata(&ext_key)?;
        }
        Ok(())
    }

    pub(super) fn u64_to_i64(kind: &str, value: u64) -> StorageBackendResult<i64> {
        i64::try_from(value).map_err(|_| {
            StorageBackendError::Other(format!(
                "ANALYZE {kind} {value} exceeds the persistent i64 range"
            ))
        })
    }

    /// Snapshot of the cardinality estimator's per-column statistics
    /// for `table`. Clean statistics are reused, including sampled scalar
    /// statistics from automatic maintenance. Dirty stats are recomputed
    /// through the same durable transaction boundary as `ANALYZE`. Use
    /// `run_analyze` to force full collection regardless of cached statistics.
    /// Persistent query planning only consumes already-collected statistics.
    pub fn column_stats(
        &self,
        table: &str,
    ) -> StorageBackendResult<BTreeMap<String, uqa_planner::ColumnStats>> {
        self.try_column_stats(table)
    }

    pub fn try_column_stats(
        &self,
        table: &str,
    ) -> StorageBackendResult<BTreeMap<String, uqa_planner::ColumnStats>> {
        self.with_direct_query_snapshot(
            false,
            |engine| engine.column_stats_in_execution(table, StatisticsRefresh::Current),
            |error| StorageBackendError::backend("column statistics query", error),
        )
    }

    pub(crate) fn column_stats_in_execution(
        &self,
        table: &str,
        refresh: StatisticsRefresh,
    ) -> StorageBackendResult<BTreeMap<String, uqa_planner::ColumnStats>> {
        self.column_stats_snapshot_in_execution(table, refresh)
            .map(|columns| columns.to_owned_map())
    }

    fn column_stats_snapshot_in_execution(
        &self,
        table: &str,
        refresh: StatisticsRefresh,
    ) -> StorageBackendResult<ColumnStatistics> {
        self.synchronize_table_data()?;
        let canonical_name = self
            .try_resolve_table_name(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        let t = self
            .try_table(&canonical_name)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        if *t.column_stats_dirty.read() {
            if self.storage.catalog.is_none() {
                // Memory-only lazy collection has no durable publication and
                // must not invalidate the statement currently being planned.
                let due = match refresh {
                    StatisticsRefresh::Current => true,
                    StatisticsRefresh::Maintained => {
                        let maintenance = t.statistics_maintenance.write();
                        maintenance.due(
                            maintenance.missing(t.column_stats.read().is_empty()),
                            crate::statistics::now_ms(),
                            crate::statistics::value_size::FORMAT_VERSION,
                        )
                    }
                };
                if due {
                    self.analyze_table(&canonical_name, &t, false, None)?;
                }
                return Ok(t.column_stats.read().clone());
            }
            self.run_analyze(Some(&canonical_name))?;
            // Starting maintenance can refresh session-local table bindings.
            let refreshed = self.try_table(&canonical_name)?.ok_or_else(|| {
                StorageBackendError::Other(format!("table `{canonical_name}` does not exist"))
            })?;
            return Ok(refreshed.column_stats.read().clone());
        }
        let stats = t.column_stats.read().clone();
        Ok(stats)
    }

    pub(crate) fn try_query_column_stats(
        &self,
        table: &str,
    ) -> StorageBackendResult<ColumnStatistics> {
        // Memory-only engines have no durable independent sessions or blob
        // I/O. Retain their automatic lazy refresh at this boundary.
        if self.storage.provider.is_none() && self.query_table_snapshots.is_none() {
            return self.column_stats_snapshot_in_execution(table, StatisticsRefresh::Maintained);
        }
        let table = self
            .try_query_table(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        // Cardinality estimates must never turn a projection or EXPLAIN into
        // a synchronous full-table ANALYZE (including unrelated BLOB fields).
        // Keep using the last collected estimate while the database worker
        // refreshes it. A genuinely new table uses ordinary planner estimates.
        let stats = table.column_stats.read().clone();
        Ok(stats)
    }

    pub(crate) fn read_index_statistics<T>(
        &self,
        table: &str,
        identity: &[u8; 16],
        project: impl FnOnce(&uqa_planner::cardinality::IndexColumnStatistics) -> T,
    ) -> Result<Option<T>, uqa_sql::SQLError> {
        let Some(state) = self.try_query_table(table).map_err(|error| {
            uqa_sql::catalog::errors::storage_error("index statistics table", &error)
        })?
        else {
            return Ok(None);
        };
        let columns = state.column_stats.read();
        Ok(columns.index_statistics_for(identity).map(project))
    }

    pub(crate) fn project_column_statistics(
        column_name: &str,
        stats: &uqa_planner::ColumnStats,
        inherited: bool,
    ) -> uqa_execution::catalog::services::CatalogColumnStatistic {
        uqa_execution::catalog::services::CatalogColumnStatistic {
            column_name: column_name.to_owned(),
            row_count: stats.effective_distribution_row_count(),
            null_count: stats.null_count,
            distinct_count: stats.distinct_count,
            avg_width: stats.avg_width,
            inherited,
            pg_stadistinct: stats.pg_stadistinct,
            min_value: stats.min_value.clone(),
            max_value: stats.max_value.clone(),
            histogram: stats.histogram.clone(),
            mcv_values: stats.mcv_values.clone(),
            mcv_frequencies: stats.mcv_frequencies.clone(),
        }
    }

    pub(crate) fn table_column_statistics(
        &self,
        table: &str,
    ) -> Result<Vec<uqa_execution::catalog::services::CatalogColumnStatistic>, uqa_sql::SQLError>
    {
        let Some(state) = self.try_query_table(table).map_err(|error| {
            uqa_sql::SQLError::Internal(format!("resolve table `{table}`: {error}"))
        })?
        else {
            return Ok(Vec::new());
        };
        let is_partitioned = state.hierarchy.read().partition_spec.is_some();
        let column_stats = state.column_stats.read();
        let mut has_children_cache: Option<bool> = None;
        let mut projected = Vec::with_capacity(column_stats.len());
        for (column_name, cs) in column_stats.iter() {
            if let Some(local) = cs.local_stats.as_deref() {
                projected.push(Self::project_column_statistics(column_name, local, false));
            }
            let resolved_inherited = if is_partitioned {
                Some(true)
            } else if let Some(flag) = cs.inherited {
                Some(flag)
            } else {
                // Legacy plain-array distributions have unknown provenance on ordinary parents with children;
                // only standalone tables without children can be identified as local without refreshing.
                let has_children = *has_children_cache.get_or_insert_with(|| {
                    self.query_hierarchy_scan_tables(table, true)
                        .is_ok_and(|members| members.len() > 1)
                });
                (!has_children).then_some(false)
            };
            if let Some(inherited) = resolved_inherited {
                projected.push(Self::project_column_statistics(column_name, cs, inherited));
            }
        }
        Ok(projected)
    }
}
