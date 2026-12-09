//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the local table's prepared index declarations to its retained ANALYZE sample.

use super::{ColumnStatistics, Engine, StorageBackendError, StorageBackendResult};
use uqa_execution::maintenance::analyze::indexes::{IndexObservations, LocalSample};
use uqa_planner::cardinality::IndexColumnStatistics;
use uqa_storage::read_control::StorageReadControl;

#[derive(Clone, Copy)]
pub(super) struct LocalIndexes<'a> {
    pub(super) table: &'a str,
    pub(super) previous: &'a ColumnStatistics,
    pub(super) collect_expressions: bool,
    pub(super) reads: &'a StorageReadControl,
}

#[derive(Clone, Copy)]
pub(super) enum AnalyzePopulation<'a> {
    Local(Option<LocalIndexes<'a>>),
    Inherited,
}

impl<'a> AnalyzePopulation<'a> {
    pub(super) fn indexes(self) -> Option<LocalIndexes<'a>> {
        match self {
            Self::Local(indexes) => indexes,
            Self::Inherited => None,
        }
    }
}

impl Engine {
    pub(super) fn analyze_index_statistics(
        &self,
        heap: ColumnStatistics,
        local: LocalIndexes<'_>,
        sample: LocalSample<'_>,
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
            let previous = local
                .previous
                .index_statistics_for(&identity)
                .map(|index| &index.columns);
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
                    let columns = Self::compile_analyze_observations(
                        &observed,
                        &keys,
                        &types,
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
            Ok((identity, IndexColumnStatistics { rows, columns }))
        });
        heap.with_index_statistics(results, control)
            .map_err(|error| StorageBackendError::backend("ANALYZE index statistics", error))
    }
}
