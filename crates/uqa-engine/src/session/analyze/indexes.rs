//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the local table's prepared index declarations to its retained ANALYZE sample.

use super::{ColumnStatistics, Engine, StorageBackendError, StorageBackendResult};
use uqa_execution::maintenance::analyze::{indexes::IndexObservations, sample::AnalyzeSample};
use uqa_planner::cardinality::IndexColumnStatistics;
use uqa_storage::read_control::StorageReadControl;

#[derive(Clone, Copy)]
pub(super) struct LocalIndexes<'a> {
    pub(super) table: &'a str,
    pub(super) previous: &'a ColumnStatistics,
    pub(super) state: &'a super::TableState,
    pub(super) dead: u64,
    pub(super) collect_expressions: bool,
    pub(super) reads: &'a StorageReadControl,
}

impl Engine {
    pub(super) fn analyze_index_statistics(
        &self,
        heap: ColumnStatistics,
        local: LocalIndexes<'_>,
        sample: AnalyzeSample<'_>,
        sample_rows: u64,
        population: u64,
        workspace: usize,
    ) -> StorageBackendResult<ColumnStatistics> {
        let definitions = self.physical_index_definitions()?;
        let control = local.reads.production_control();
        let expressions = self
            .constraint_execution_context()
            .index_expressions()
            .with_control(control);
        // Both views retain the same admitted column distributions. The
        // index iterator borrows one while the other takes its populations.
        let widths = heap.clone();
        let declarations = local.state.columns.snapshot();
        let results = definitions.analyze_indexes(local.table).map(|index| {
            let identity = index.identity();
            let observed = index.collect(
                sample,
                expressions,
                local.reads,
                workspace,
                local.collect_expressions,
                crate::statistics::value_size::accepts,
            )?;
            let prior = local.previous.index_statistics_for(&identity);
            let previous = prior.map(|index| &index.columns);
            let preserved = || previous.cloned().unwrap_or_default();
            let projected_rows = |accepted| {
                if sample_rows == 0 {
                    return Ok(0);
                }
                u64::try_from(
                    (u128::from(accepted) * u128::from(population))
                        .div_ceil(u128::from(sample_rows)),
                )
                .map_err(|_| uqa_sql::SQLError::Internal("index row count exceeds bigint".into()))
            };
            let (rows, columns) = match observed {
                IndexObservations::AllRows => (population, preserved()),
                IndexObservations::MatchingRows(accepted) => {
                    (projected_rows(accepted)?, preserved())
                }
                IndexObservations::Expressions {
                    attributes,
                    types,
                    observed,
                } => {
                    let rows = projected_rows(observed.row_count)?;
                    let keys: Vec<_> = attributes
                        .into_iter()
                        .map(IndexColumnStatistics::attribute_key)
                        .collect();
                    let columns = self
                        .compile_analyze_observations(
                            &observed,
                            &keys,
                            &super::AnalyzeAttributes {
                                types,
                                targets: Vec::new(),
                            },
                            Some(rows),
                            control,
                        )
                        .map_err(|error| {
                            uqa_sql::catalog::errors::storage_error(
                                "ANALYZE index distributions",
                                &error,
                            )
                        })?;
                    (
                        rows,
                        columns.with_population_metadata(false, None, previous, control)?,
                    )
                }
            };
            let btree = index
                .heap_key(&declarations)
                .map(|(key, fill)| {
                    uqa_planner::cardinality::BTreeSample::sample(
                        key,
                        fill,
                        &widths,
                        rows,
                        local.dead,
                        prior.and_then(|index| index.btree),
                    )
                })
                .transpose()?;
            Ok((
                identity,
                IndexColumnStatistics {
                    rows,
                    btree,
                    columns,
                },
            ))
        });
        heap.with_index_statistics(results, control)
            .map_err(|error| StorageBackendError::backend("ANALYZE index statistics", error))
    }
}
