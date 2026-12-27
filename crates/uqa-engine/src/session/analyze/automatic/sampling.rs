//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded reservoir and projected column values across a relation hierarchy.

use super::super::{AnalyzeCommand, Phase};
use crate::Engine;
use uqa_core::memory::ProductionControl;
use uqa_execution::maintenance::analyze::{
    reservoir::sample_relations,
    values::{collect_reservoir, AnalyzeSource},
};
use uqa_storage::{StorageBackendError, StorageBackendResult};

pub(in crate::session::analyze) fn collect_sample<'source>(
    engine: &Engine,
    sources: impl IntoIterator<Item = StorageBackendResult<AnalyzeSource<'source>>>,
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    control: ProductionControl<'_>,
    command: &AnalyzeCommand<'_>,
    population: super::super::AnalyzePopulation<'_>,
) -> StorageBackendResult<(uqa_planner::ColumnStatistics, u64)> {
    let workspace = engine
        .work_mem_bytes()
        .map_err(|error| StorageBackendError::backend("automatic ANALYZE workspace", error))?;
    let reservoir = sample_relations(sources, workspace, control, &engine.runtime.cancellation)
        .map_err(|error| StorageBackendError::backend("automatic ANALYZE sampling", error))?;
    let inputs = collect_reservoir(
        &reservoir,
        columns,
        column_types,
        workspace,
        &engine.runtime.cancellation,
        control,
        crate::statistics::value_size::accepts,
    )
    .map_err(|error| StorageBackendError::backend("automatic ANALYZE values", error))?;
    command.phase(Phase::ComputeStatistics);
    let sample_count = inputs.row_count;
    let statistics = Engine::compile_analyze_observations(
        &inputs,
        columns,
        column_types,
        Some(reservoir.population),
        control,
    )?;
    let sample = uqa_execution::maintenance::analyze::sample::AnalyzeSample::Reservoir(&reservoir);
    let statistics = if let Some(indexes) = population.indexes {
        engine.analyze_index_statistics(
            statistics,
            indexes,
            sample,
            sample_count,
            reservoir.population,
            workspace,
        )?
    } else {
        statistics
    };
    population.collect_extended(engine, command, columns, sample, reservoir.population)?;
    Ok((statistics, reservoir.population))
}
