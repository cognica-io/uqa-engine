//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A streaming, unordered range can stop at the requested prefix. A bitmap must first collect the matching keys.

use super::{
    literal_count, BinaryOp, CardinalityEstimator, ComputePlan, ProductionControl, QueryBlockPlan,
    SQLError, ScalarExpr, SourcePlan, SourceStatistics,
};
use crate::cardinality::{scalar_column, HeapEstimate, INEQUALITY_SELECTIVITY};
use uqa_sql::plan::AccessPathPlan;

pub(crate) fn prefer_heap_prefix(
    block: &QueryBlockPlan,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let limit = match &block.limit {
        None => f64::INFINITY,
        Some(value) => match literal_count(value) {
            Some(rows) => rows,
            None => return Ok(false),
        },
    };
    let offset = match &block.offset {
        None => 0.0,
        Some(value) => match literal_count(value) {
            Some(rows) => rows,
            None => return Ok(false),
        },
    };
    if !matches!(block.access, AccessPathPlan::OperatorTree { .. })
        || !matches!(block.compute, ComputePlan::Project)
        || block.distinct
        || !block.distinct_on.is_empty()
        || !block.order_by.is_empty()
        || block.with_ties
        || !block.subqueries.is_empty()
    {
        return Ok(false);
    }
    let Some(SourcePlan::Table {
        name,
        executable_query: None,
        ..
    }) = &block.from
    else {
        return Ok(false);
    };
    let Some(predicate @ ScalarExpr::Binary { op, lhs, rhs }) = &block.r#where else {
        return Ok(false);
    };
    if !matches!(
        op.uncollated(),
        BinaryOp::Greater | BinaryOp::GreaterEqual | BinaryOp::Less | BinaryOp::LessEqual
    ) || scalar_column(lhs).is_some() == scalar_column(rhs).is_some()
    {
        return Ok(false);
    }
    control.check()?;
    let Some(stats) = statistics.relation_statistics(name) else {
        return Ok(false);
    };
    let Some(heap) = statistics.heap_estimate(name, stats.row_count)? else {
        return Ok(false);
    };
    // Column distributions can be refreshed independently of the catalog
    // heap population. A histogram for a handful of rows cannot describe
    // the synthetic ten-page input used before the first measurement.
    let selectivity = if heap.sampled {
        let mut cardinality = CardinalityEstimator::new();
        cardinality.range_selectivity = INEQUALITY_SELECTIVITY;
        cardinality
            .scalar_selectivity_with_control(predicate, &stats, control)?
            .raw()
    } else {
        INEQUALITY_SELECTIVITY
    };
    Ok(heap_prefix_costs_less(heap, selectivity, limit + offset))
}

/// PostgreSQL 18 costsize.c and selfuncs.c, in sequential-page units. A value-index scan has at least one random page of startup work and cannot emit any row before the candidate set is complete.
fn heap_prefix_costs_less(heap: HeapEstimate, selectivity: f64, demand: f64) -> bool {
    const RANDOM_PAGE: f64 = 4.0;
    const CPU_TUPLE: f64 = 0.01;
    const CPU_INDEX_TUPLE: f64 = 0.005;
    const CPU_OPERATOR: f64 = 0.0025;
    let rows = heap.rows as f64;
    let pages = heap.pages as f64;
    let matches = (rows * selectivity).round().max(1.0);
    let fraction = (demand / matches).min(1.0);
    let heap_cost = pages + rows * (CPU_TUPLE + CPU_OPERATOR);
    // Include bitmap insertion and interpolate page locality for the selected heap fraction.
    let startup = RANDOM_PAGE + matches * (CPU_INDEX_TUPLE + CPU_OPERATOR + 0.1 * CPU_OPERATOR);
    let fetched = ((2.0 * pages * matches) / (2.0 * pages + matches))
        .ceil()
        .min(pages);
    let per_page = if fetched >= 2.0 {
        RANDOM_PAGE - (RANDOM_PAGE - 1.0) * (fetched / pages).sqrt()
    } else {
        RANDOM_PAGE
    };
    let bitmap_run = fetched * per_page + matches * (CPU_TUPLE + CPU_OPERATOR);
    heap_cost * fraction < startup + bitmap_run * fraction
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_sql::{ast::ColumnDef, ColumnType};

    #[test]
    fn one_sided_range_uses_prefix_work_and_the_sampled_population() {
        let columns = [
            ColumnDef::nullable("k", ColumnType::Integer),
            ColumnDef::nullable("n", ColumnType::Integer),
        ];
        let fresh = HeapEstimate::from_columns(&columns, 5, None);
        assert_eq!((fresh.rows, fresh.pages), (2260, 10));
        assert!(!fresh.sampled);
        assert!(heap_prefix_costs_less(fresh, INEQUALITY_SELECTIVITY, 3.0));
        assert!(!heap_prefix_costs_less(
            fresh,
            INEQUALITY_SELECTIVITY,
            1000.0
        ));
        let analyzed = HeapEstimate::from_columns(&columns, 5, Some((5, 1)));
        assert!(analyzed.sampled);
        assert!(heap_prefix_costs_less(analyzed, 1.0, f64::INFINITY));
    }
}
