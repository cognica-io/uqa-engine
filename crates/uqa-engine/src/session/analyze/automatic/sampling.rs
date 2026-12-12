//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded reservoir and projected column values across a relation hierarchy.

use std::collections::BTreeMap;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_execution::maintenance::analyze::{reservoir::sample_relations, values::AnalyzeSource};
use uqa_storage::{StorageBackendError, StorageBackendResult};

use super::super::{
    build_analyze_stats, collect_analyze_values, AnalyzeCommand, ColumnAnalyzeValues,
    HierarchyAnalyzeInputs, Phase,
};
use crate::{ColumnStatsMap, Engine};

pub(in crate::session::analyze) fn collect_sample<'source>(
    engine: &Engine,
    sources: impl IntoIterator<Item = StorageBackendResult<AnalyzeSource<'source>>>,
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    control: ProductionControl<'_>,
    command: &AnalyzeCommand<'_>,
    population: super::super::AnalyzePopulation<'_>,
) -> StorageBackendResult<(uqa_planner::ColumnStatistics, u64)> {
    let reservoir = sample_relations(sources, control, &engine.runtime.cancellation)
        .map_err(|error| StorageBackendError::backend("automatic ANALYZE sampling", error))?;
    let mut values = columns
        .iter()
        .map(|column| (column.clone(), ColumnAnalyzeValues::default()))
        .collect::<BTreeMap<_, _>>();
    let mut null_counts = columns
        .iter()
        .map(|column| (column.clone(), 0_u64))
        .collect::<BTreeMap<_, _>>();
    for (index, snapshot) in reservoir.stores.iter().enumerate() {
        let mut selected = ProductionVec::new(control);
        for id in reservoir.relation_ids(index) {
            selected.push_copy(id).map_err(|error| {
                StorageBackendError::backend(
                    "automatic ANALYZE selection",
                    uqa_sql::SQLError::from(error),
                )
            })?;
        }
        let (mut member_values, member_nulls) = collect_analyze_values(
            snapshot.as_ref(),
            &selected,
            columns,
            column_types,
            &control,
        )?;
        for column in columns {
            values
                .get_mut(column)
                .expect("initialized sample column")
                .extend(member_values.remove(column).unwrap_or_default());
            *null_counts
                .get_mut(column)
                .expect("initialized sample null counter") += member_nulls[column];
        }
    }
    command.phase(Phase::ComputeStatistics);
    let sample_count = reservoir.len() as u64;
    let mut statistics = build_analyze_stats(
        columns,
        column_types,
        HierarchyAnalyzeInputs {
            row_count: sample_count,
            estimated_population: Some(reservoir.population),
            values,
            null_counts,
        },
    )?;
    extrapolate(&mut statistics, sample_count, reservoir.population);
    let sample = uqa_execution::maintenance::analyze::sample::AnalyzeSample::Reservoir(&reservoir);
    let statistics = if let Some(indexes) = population.indexes {
        let workspace = engine
            .work_mem_bytes()
            .map_err(|error| StorageBackendError::backend("automatic ANALYZE workspace", error))?;
        engine.analyze_index_statistics(
            statistics.into(),
            indexes,
            sample,
            sample_count,
            reservoir.population,
            workspace,
        )?
    } else {
        statistics.into()
    };
    population.collect_extended(engine, command, columns, sample, reservoir.population)?;
    Ok((statistics, reservoir.population))
}

fn extrapolate(statistics: &mut ColumnStatsMap, sample_count: u64, row_count: u64) {
    if sample_count == 0 || sample_count == row_count {
        return;
    }
    for value in statistics.values_mut() {
        value.null_count =
            (value.null_count as f64 * row_count as f64 / sample_count as f64).round() as u64;
        // Scale high-distinctness estimates; retain observed support for
        // low-cardinality categories. Cost estimates do not affect results.
        if value.distinct_count * 10 > sample_count {
            value.distinct_count = ((value.distinct_count as f64 * row_count as f64
                / sample_count as f64)
                .round() as u64)
                .min(row_count - value.null_count);
        }
        value.row_count = row_count;
    }
}
