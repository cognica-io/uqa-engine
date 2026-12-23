//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cost the rows consumed before a heap scan, index probe or bitmap can return the requested prefix.

use super::{
    literal_count, BinaryOp, CardinalityEstimator, ComputePlan, ProductionControl, QueryBlockPlan,
    SQLError, ScalarExpr, SourcePlan, SourceStatistics,
};
use crate::cardinality::{scalar_column, HeapEstimate, INEQUALITY_SELECTIVITY};
use uqa_sql::plan::AccessPathPlan;

// selfuncs.c uses DEFAULT_EQ_SEL when the selected column lacks a sample.
const DEFAULT_EQ_SEL: f64 = 1.0 / 200.0;

pub(crate) fn choose_scan(
    block: &QueryBlockPlan,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> Result<Option<AccessPathPlan>, SQLError> {
    let limit = match &block.limit {
        None => f64::INFINITY,
        Some(value) => match literal_count(value) {
            Some(rows) => rows,
            None => return Ok(None),
        },
    };
    let offset = match &block.offset {
        None => 0.0,
        Some(value) => match literal_count(value) {
            Some(rows) => rows,
            None => return Ok(None),
        },
    };
    if !matches!(block.access, AccessPathPlan::OperatorTree { .. })
        || !matches!(block.compute, ComputePlan::Project)
        || block.distinct
        || !block.distinct_on.is_empty()
        || block.with_ties
        || !block.subqueries.is_empty()
    {
        return Ok(None);
    }
    let Some(SourcePlan::Table {
        name,
        executable_query: None,
        ..
    }) = &block.from
    else {
        return Ok(None);
    };
    let Some(predicate @ ScalarExpr::Binary { op, lhs, rhs }) = &block.r#where else {
        return Ok(None);
    };
    if !matches!(
        op.uncollated(),
        BinaryOp::Equal
            | BinaryOp::Greater
            | BinaryOp::GreaterEqual
            | BinaryOp::Less
            | BinaryOp::LessEqual
    ) || scalar_column(lhs).is_some() == scalar_column(rhs).is_some()
    {
        return Ok(None);
    }
    let field = scalar_column(lhs)
        .or_else(|| scalar_column(rhs))
        .expect("one column");
    let equality = matches!(op.uncollated(), BinaryOp::Equal);
    let ordered = !block.order_by.is_empty();
    if ordered
        && (equality || block.order_by.len() != 1 || !orders_by_field(block, field, control)?)
    {
        return Ok(None);
    }
    control.check()?;
    let Some(mut stats) = statistics.relation_statistics(name) else {
        return Ok(None);
    };
    let Some(heap) = statistics.heap_estimate(name, stats.row_count, field)? else {
        return Ok(None);
    };
    let selectivity = if equality
        && statistics
            .lookup_column(name, field)
            .is_some_and(|column| column.unique)
    {
        1.0 / (heap.rows as f64).max(1.0)
    } else if heap.sampled {
        stats.row_count = heap.rows;
        let mut estimator = CardinalityEstimator::new();
        estimator.default_selectivity = DEFAULT_EQ_SEL;
        estimator.range_selectivity = INEQUALITY_SELECTIVITY;
        estimator
            .scalar_selectivity_with_control(predicate, &stats, control)?
            .raw()
    } else if equality {
        DEFAULT_EQ_SEL
    } else {
        INEQUALITY_SELECTIVITY
    };
    let correlation = heap
        .sampled
        .then(|| stats.column(field))
        .flatten()
        .and_then(|column| column.correlation)
        .map_or(0.0, f64::from);
    Ok(scan_path(
        heap,
        selectivity,
        limit + offset,
        ordered,
        correlation,
    ))
}

fn orders_by_field(
    block: &QueryBlockPlan,
    field: &str,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let key = &block.order_by[0].expr;
    // The bound execution schema owns star expansion. Its ordinals cannot
    // be inferred from the number of raw target expressions.
    if block
        .projections
        .iter()
        .any(|item| matches!(item.expr, ScalarExpr::Star | ScalarExpr::QualifiedStar(_)))
    {
        return Ok(scalar_column(key) == Some(field));
    }
    let labels =
        uqa_sql::semantics::projection_labels_with_control(&block.projections, &[], control)?;
    let target =
        uqa_sql::semantics::direct_output_position(key, labels.iter(), "ORDER BY", control)?;
    let expr = target.map_or(key, |index| &block.projections[index].expr);
    Ok(scalar_column(expr) == Some(field))
}

/// PostgreSQL 18 costsize.c, in sequential-page units. A bitmap must collect
/// every matching key before visiting the first heap tuple. A plain index scan
/// can stop early and a correlated range can read consecutive heap pages.
fn scan_path(
    heap: HeapEstimate,
    selectivity: f64,
    demand: f64,
    ordered: bool,
    correlation: f64,
) -> Option<AccessPathPlan> {
    const DESCENT_COMPARISONS_PER_LEVEL: f64 = 50.0;
    const RANDOM_PAGE: f64 = 4.0;
    const CPU_TUPLE: f64 = 0.01;
    const CPU_INDEX_TUPLE: f64 = 0.005;
    const CPU_OPERATOR: f64 = 0.0025;
    let rows = heap.rows as f64;
    let pages = heap.pages as f64;
    let matches = (rows * selectivity).round().max(1.0);
    let fraction = (demand / matches).min(1.0);
    let full_heap = pages + rows * (CPU_TUPLE + CPU_OPERATOR);
    let heap_cost = if ordered {
        let sort_rows = matches.min(2.0 * demand).max(2.0);
        full_heap + matches * CPU_OPERATOR * (2.0 * sort_rows.log2() + 1.0)
    } else {
        full_heap * fraction
    };
    let fetched = ((2.0 * pages * matches) / (2.0 * pages + matches))
        .ceil()
        .min(pages);
    let per_page = if fetched >= 2.0 {
        RANDOM_PAGE - (RANDOM_PAGE - 1.0) * (fetched / pages).sqrt()
    } else {
        RANDOM_PAGE
    };
    // btcostestimate charges the descent once. Only a bitmap must
    // finish reading the index before it can return a row to LIMIT.
    let comparisons =
        rows.max(1.0).log2().ceil() + DESCENT_COMPARISONS_PER_LEVEL * f64::from(heap.index_levels);
    let descent = comparisons * CPU_OPERATOR;
    let tree_pages = (selectivity * f64::from(heap.index_pages)).ceil().max(1.0);
    let lookup = tree_pages * RANDOM_PAGE + matches * (CPU_INDEX_TUPLE + CPU_OPERATOR);
    let bitmap_start = descent + lookup + matches * 0.1 * CPU_OPERATOR;
    let bitmap_run = fetched * per_page + matches * (CPU_TUPLE + CPU_OPERATOR);
    let bitmap = bitmap_start + bitmap_run * fraction;
    let random = fetched * RANDOM_PAGE;
    let sequential = RANDOM_PAGE + ((selectivity * pages).ceil() - 1.0).max(0.0);
    let index_pages = random + correlation.powi(2) * (sequential - random);
    let index = descent + (lookup + index_pages + matches * CPU_TUPLE) * fraction;
    if heap_cost < index && (ordered || heap_cost < bitmap) {
        Some(AccessPathPlan::Sequential)
    } else if !ordered && bitmap < index {
        Some(AccessPathPlan::Bitmap)
    } else {
        None
    }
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
        let fresh = HeapEstimate::from_columns(&columns, 5, None, "k").unwrap();
        assert_eq!((fresh.rows, fresh.pages), (2260, 10));
        assert!(!fresh.sampled);
        let range = |heap, demand| scan_path(heap, INEQUALITY_SELECTIVITY, demand, false, 0.0);
        assert!(matches!(
            range(fresh, 3.0),
            Some(AccessPathPlan::Sequential)
        ));
        assert!(matches!(range(fresh, 1000.0), Some(AccessPathPlan::Bitmap)));
        let analyzed = HeapEstimate::from_columns(&columns, 5, Some((5, 1)), "k").unwrap();
        assert!(analyzed.sampled);
        assert!(matches!(
            range(analyzed, f64::INFINITY),
            Some(AccessPathPlan::Sequential)
        ));
        let one =
            |heap: HeapEstimate| scan_path(heap, 1.0 / heap.rows as f64, f64::INFINITY, false, 0.0);
        assert!(one(fresh).is_none());
        assert!(scan_path(fresh, DEFAULT_EQ_SEL, 1.0, false, 0.0).is_none());
        assert!(matches!(
            scan_path(fresh, DEFAULT_EQ_SEL, f64::INFINITY, false, 0.0),
            Some(AccessPathPlan::Bitmap)
        ));
        assert!(matches!(one(analyzed), Some(AccessPathPlan::Sequential)));
    }
    #[test]
    fn new_pages_use_the_measured_density_until_analysis() {
        let columns = ["id", "v", "k"].map(|name| ColumnDef::nullable(name, ColumnType::Integer));
        let estimate =
            |rows| HeapEstimate::from_columns(&columns, 1000, Some((rows, 1)), "id").unwrap();
        let before = estimate(40);
        let after = estimate(1000);
        assert_eq!((before.pages, before.rows), (6, 240));
        assert_eq!((after.pages, after.rows), (6, 1000));
        let ordered = |heap| scan_path(heap, 0.9, f64::INFINITY, true, 1.0);
        assert!(matches!(ordered(before), Some(AccessPathPlan::Sequential)));
        assert!(ordered(after).is_none());
    }
}
