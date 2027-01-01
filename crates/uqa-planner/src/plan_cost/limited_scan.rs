//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cost the rows consumed before a heap scan, index probe or bitmap can return the requested prefix.

use super::{
    literal_count, BinaryOp, CardinalityEstimator, PlanCost, ProductionControl, QueryBlockPlan,
    SQLError, ScalarExpr, SourcePlan, SourceStatistics, CPU_OPERATOR, CPU_TUPLE, STD_FUZZ_FACTOR,
};
use crate::cardinality::{scalar_column, HeapEstimate, INEQUALITY_SELECTIVITY};
use uqa_sql::plan::AccessPathPlan;

// selfuncs.c uses DEFAULT_EQ_SEL when the selected column lacks a sample.
const DEFAULT_EQ_SEL: f64 = 1.0 / super::DEFAULT_NUM_DISTINCT;

pub(super) fn covering_access(
    block: &QueryBlockPlan,
    statistics: &dyn SourceStatistics,
    heap: HeapEstimate,
    field: &str,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    Ok(heap.visible_fraction > 0.0
        && block.locking.is_empty()
        && statistics.index_covers_scan(block, field, control)?)
}

pub(crate) fn choose_scan(
    block: &QueryBlockPlan,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> Result<Option<AccessPathPlan>, SQLError> {
    let Some(limit) = block
        .limit
        .as_ref()
        .map_or(Some(f64::INFINITY), literal_count)
    else {
        return Ok(None);
    };
    let Some(offset) = block.offset.as_ref().map_or(Some(0.0), literal_count) else {
        return Ok(None);
    };
    if !matches!(block.access, AccessPathPlan::OperatorTree { .. })
        || !(block.projects_input() || block.reduces_scan())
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
    let Some(predicate) = &block.r#where else {
        return Ok(None);
    };
    let Some((field, equality)) = comparison(predicate) else {
        return Ok(None);
    };
    // The generic inequality estimate cannot predict how many heap rows
    // precede a bound supplied at execution. Keep the operator tree so a
    // limited read can seek to that bound and stop at the requested prefix.
    if block.limited_range_column().is_some() {
        return Ok(None);
    }
    let adjacent = block.distinct_scan_key().and_then(scalar_column) == Some(field)
        && statistics.heap_columns(name)?.is_some_and(|heap| {
            heap.columns
                .iter()
                .find(|column| column.name == field)
                .is_some_and(uqa_sql::catalog::index::lookup::value_index_matches_column_order)
        });
    let demand = if block.reduces_scan() && !adjacent {
        f64::INFINITY
    } else {
        limit + offset
    };
    // A sort shared by all paths consumes the entire input, even under
    // LIMIT. Preserve an index-ordered prefix for additional order keys.
    let (ordered, demand) = if block.order_by.is_empty() {
        (false, demand)
    } else if equality {
        let fixed = block.order_by.len() == 1
            && block.order_key_is_fixed(order_expression(block, control)?);
        (false, if fixed { demand } else { f64::INFINITY })
    } else if scalar_column(order_expression(block, control)?) != Some(field) {
        (false, f64::INFINITY)
    } else {
        (true, demand)
    };
    control.check()?;
    let Some(stats) = super::scan_statistics(statistics, name, Some(predicate)) else {
        return Ok(None);
    };
    let Some(sample) = comparison_sample(
        statistics,
        name,
        predicate,
        &stats,
        (field, equality),
        control,
    )?
    else {
        return Ok(None);
    };
    let covering = covering_access(block, statistics, sample.heap, field, control)?;
    let order = if adjacent {
        ScanOrder::Distinct(distinct_prefix(
            stats.columns.local(field),
            sample.heap.rows,
        ))
    } else if !ordered {
        ScanOrder::Unordered
    } else if block.order_by.len() == 1 {
        ScanOrder::Complete
    } else {
        ScanOrder::Prefix(distinct_prefix(
            stats.columns.local(field),
            sample.heap.rows,
        ))
    };
    Ok(scan_path(
        sample.heap,
        sample.selectivity,
        demand,
        order,
        sample.correlation,
        covering,
    ))
}

struct ComparisonSample {
    heap: HeapEstimate,
    selectivity: f64,
    correlation: f64,
}

/// Both the optimizer and the selected path consume the identical population
/// and distribution. An access estimate from a retrieval operator describes
/// its own units, not the page and tuple charges of this scan.
fn comparison_sample(
    statistics: &dyn SourceStatistics,
    name: &str,
    predicate: &ScalarExpr,
    stats: &super::RelationStats,
    (field, equality): (&str, bool),
    control: &ProductionControl<'_>,
) -> Result<Option<ComparisonSample>, SQLError> {
    let Some(heap) = statistics.heap_estimate(name, stats.row_count, field)? else {
        return Ok(None);
    };
    let selectivity = if equality
        && statistics
            .lookup_column(name, field)
            .is_some_and(|column| column.unique)
    {
        unique_selectivity(heap)
    } else if heap.sampled {
        let stats = crate::cardinality::RelationStatsRef {
            row_count: heap.rows,
            columns: &stats.columns,
        };
        let mut estimator = CardinalityEstimator::new();
        estimator.default_selectivity = DEFAULT_EQ_SEL;
        estimator.range_selectivity = INEQUALITY_SELECTIVITY;
        estimator
            .scalar_selectivity_with_statistics(predicate, stats, control)?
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
    Ok(Some(ComparisonSample {
        heap,
        selectivity,
        correlation,
    }))
}

impl super::PlanCostEstimator<'_, '_> {
    /// Adjacent duplicate removal can emit the first input immediately.
    /// Plain and hash aggregates consume their input before forming tuples.
    pub(super) fn reduce_scan(
        &self,
        block: &QueryBlockPlan,
        path: &uqa_sql::result::explain::RelationScan,
        units: f64,
        cost: &mut PlanCost,
    ) -> Result<(), SQLError> {
        let mut hash_keys = 0;
        let rows = if block.distinct {
            let layout = path
                .layout
                .as_ref()
                .ok_or_else(|| SQLError::Internal("DISTINCT lost its scan outputs".into()))?;
            hash_keys = layout.output.len();
            self.distinct_groups(block, layout, cost.rows)?
        } else {
            1.0
        };
        let adjacent = matches!(
            path.reduction,
            Some(uqa_sql::result::explain::ScanReduction::Unique)
        );
        reduce_cost(cost, units + hash_keys as f64, rows, adjacent);
        Ok(())
    }

    /// estimate_num_groups discounts distinct values by the probability that
    /// none of their occurrences survived the scan qualification.
    fn distinct_groups(
        &self,
        block: &QueryBlockPlan,
        layout: &uqa_sql::result::explain::ScanLayout,
        rows: f64,
    ) -> Result<f64, SQLError> {
        let Some(SourcePlan::Table {
            name,
            bound_columns,
            ..
        }) = block.from.as_ref()
        else {
            return Ok(rows);
        };
        let Some(table) = self.statistics.heap_columns(name)? else {
            return Ok(rows);
        };
        let Some(population) = table
            .measured
            .map(|size| size.rows)
            .filter(|&rows| rows > 0)
        else {
            return Ok(rows);
        };
        let fields = uqa_sql::semantics::bound_source_fields_with_control(
            table.columns.iter().map(|column| column.name.as_str()),
            bound_columns.as_deref(),
            None,
            &self.control,
        )?;
        let mut largest: f64 = 1.0;
        let mut distinct = 1.0;
        let mut count = 0;
        for (offset, position) in layout.output.iter().enumerate() {
            self.control.check()?;
            let Some(position) = *position else {
                return Ok(rows);
            };
            if layout.output[..offset].contains(&Some(position)) {
                continue;
            }
            let Some(column) = fields
                .get(position)
                .and_then(|name| table.statistics.local(name))
            else {
                return Ok(rows);
            };
            let classes = column.distinct_for_population(population) as f64;
            largest = largest.max(classes);
            distinct *= classes;
            count += 1;
        }
        let tuples = population as f64;
        if count > 1 {
            distinct = distinct.min(largest.max(tuples * 0.1));
        }
        Ok(surviving_groups(distinct, tuples, rows))
    }

    pub(super) fn prefix_groups(
        &self,
        block: &QueryBlockPlan,
        path: &uqa_sql::result::explain::RelationScan,
        rows: f64,
    ) -> Result<Option<f64>, SQLError> {
        if path.presorted_key.is_none() {
            return Ok(None);
        }
        let Some(SourcePlan::Table { name, .. }) = &block.from else {
            return Err(SQLError::Internal("ordered scan lost its source".into()));
        };
        let Some(field) = path.index_columns.as_ref().and_then(|keys| keys.first()) else {
            return Err(SQLError::Internal("ordered scan lost its key".into()));
        };
        let table = self.statistics.heap_columns(name)?;
        let n = table.as_ref().and_then(|t| t.measured).map_or_else(
            || self.statistics.relation_row_count(name).unwrap_or_default(),
            |s| s.rows,
        );
        let ndv = distinct_prefix(table.as_ref().and_then(|t| t.statistics.local(field)), n);
        Ok(Some(surviving_groups(ndv, n as f64, rows)))
    }

    pub(super) fn physical_scan(
        &self,
        source: &SourcePlan,
        predicate: Option<&ScalarExpr>,
        path: &uqa_sql::result::explain::RelationScan,
        capture: Option<&super::Capture<'_, '_>>,
    ) -> Result<PlanCost, SQLError> {
        use uqa_sql::result::explain::ScanAccess;
        let Some(predicate) = predicate else {
            return self.full_scan(source, path, capture);
        };
        let SourcePlan::Table { name, .. } = source else {
            return Err(SQLError::Internal("physical scan requires a table".into()));
        };
        let stats = self.scan_statistics(name, Some(predicate), capture)?;
        if !crate::empty_sources::rejects_rows(Some(predicate)) {
            if let Some(key) = comparison(predicate) {
                if let Some(sample) =
                    comparison_sample(self.statistics, name, predicate, &stats, key, &self.control)?
                {
                    let (index, bitmap) = access_costs(
                        sample.heap,
                        sample.selectivity,
                        sample.correlation,
                        true,
                        path.access.is_index_only(),
                    );
                    return Ok(match path.access {
                        ScanAccess::Sequential => PlanCost {
                            rows: index.rows,
                            execution: full_heap_work(sample.heap),
                            startup: 0.0,
                            relations: 1,
                        },
                        ScanAccess::Index { .. } => index,
                        ScanAccess::Bitmap { .. } => bitmap,
                    });
                }
            }
        }
        self.table_work(
            name,
            Some(predicate),
            !matches!(path.access, ScanAccess::Sequential),
            &stats,
        )
    }
    /// Cost the actual unfiltered cursor selected for a direct table.
    fn full_scan(
        &self,
        source: &SourcePlan,
        path: &uqa_sql::result::explain::RelationScan,
        capture: Option<&super::Capture<'_, '_>>,
    ) -> Result<PlanCost, SQLError> {
        let SourcePlan::Table { name, .. } = source else {
            return Err(SQLError::Internal("physical scan requires a table".into()));
        };
        let stats = self.scan_statistics(name, None, capture)?;
        let key = path
            .index_columns
            .as_ref()
            .and_then(|keys| keys.first())
            .map(String::as_str);
        let heap = match key {
            Some(field) => self.statistics.scan_columns(name, field)?,
            None => self.statistics.heap_columns(name)?,
        };
        let Some(heap) = heap else {
            return Ok(self.unfiltered_table(stats.row_count));
        };
        full_scan(&heap, stats.row_count, key, path.access.is_index_only())
    }

    fn unfiltered_table(&self, rows: u64) -> PlanCost {
        PlanCost {
            rows: rows as f64,
            execution: self.unary(super::OperatorKind::TableScan, rows as f64),
            relations: 1,
            startup: 0.0,
        }
    }

    pub(super) fn index_only(&self) -> bool {
        self.scan
            .is_some_and(|(scan, _)| scan.access.is_index_only())
    }

    pub(super) fn table_path(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        allow_index: bool,
        capture: Option<&super::Capture<'_, '_>>,
    ) -> Result<PlanCost, SQLError> {
        let stats = self.scan_statistics(table, predicate, capture)?;
        self.table_work(table, predicate, allow_index, &stats)
    }

    fn table_work(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        allow_index: bool,
        stats: &super::RelationStats,
    ) -> Result<PlanCost, SQLError> {
        let mut cost = self.unfiltered_table(stats.row_count);
        if let Some(predicate) = predicate {
            if crate::empty_sources::rejects_rows(Some(predicate)) {
                cost.rows = 0.0;
                cost.execution = 0.0;
            } else if let Some(access) = allow_index
                .then(|| self.statistics.local_access_estimate(table, predicate))
                .flatten()
            {
                if access.paradigm == crate::AccessParadigm::Relational {
                    if let Some(probe) = unique_lookup(
                        table,
                        predicate,
                        stats.row_count,
                        self.statistics,
                        self.index_only(),
                    )? {
                        self.control.check()?;
                        return Ok(probe);
                    }
                }
                cost.rows = access.output_rows;
                cost.execution = access.cost;
                cost.startup = access.cost;
            } else {
                let heap = if allow_index {
                    None
                } else {
                    sequential_work(table, predicate, stats.row_count, self.statistics)?
                };
                if let Some(work) = heap {
                    cost.execution = work;
                    self.apply_selectivity(&mut cost, predicate, stats)?;
                } else {
                    self.filter(&mut cost, Some(predicate), stats)?;
                }
            }
        }
        self.control.check()?;
        Ok(cost)
    }
}

pub(super) fn comparison(predicate: &ScalarExpr) -> Option<(&str, bool)> {
    let ScalarExpr::Binary { op, lhs, rhs } = predicate else {
        return None;
    };
    let equality = match op.uncollated() {
        BinaryOp::Equal => true,
        BinaryOp::Greater | BinaryOp::GreaterEqual | BinaryOp::Less | BinaryOp::LessEqual => false,
        _ => return None,
    };
    match (scalar_column(lhs), scalar_column(rhs)) {
        (Some(field), None) | (None, Some(field)) => Some((field, equality)),
        _ => None,
    }
}

/// Heap work before any parent charges sorting, projection or a fractional LIMIT. Read current statistics when costing a retained plan.
pub(super) fn sequential_work(
    table: &str,
    predicate: &ScalarExpr,
    rows: u64,
    statistics: &dyn SourceStatistics,
) -> Result<Option<f64>, SQLError> {
    let Some((field, _)) = comparison(predicate) else {
        return Ok(None);
    };
    Ok(statistics
        .heap_estimate(table, rows, field)?
        .map(full_heap_work))
}

pub(super) fn full_heap_work(heap: HeapEstimate) -> f64 {
    heap.pages as f64 + heap.rows as f64 * (CPU_TUPLE + CPU_OPERATOR)
}

fn order_expression<'a>(
    block: &'a QueryBlockPlan,
    control: &ProductionControl<'_>,
) -> Result<&'a ScalarExpr, SQLError> {
    let key = &block.order_by[0].expr;
    // The bound execution schema owns star expansion. Its ordinals cannot
    // be inferred from the number of raw target expressions.
    if block
        .projections
        .iter()
        .any(|item| matches!(item.expr, ScalarExpr::Star | ScalarExpr::QualifiedStar(_)))
    {
        return Ok(key);
    }
    let labels =
        uqa_sql::semantics::projection_labels_with_control(&block.projections, &[], control)?;
    let target =
        uqa_sql::semantics::direct_output_position(key, labels.iter(), "ORDER BY", control)?;
    Ok(target.map_or(key, |index| &block.projections[index].expr))
}

fn distinct_prefix(column: Option<&crate::cardinality::ColumnStats>, population: u64) -> f64 {
    column.map_or(super::DEFAULT_NUM_DISTINCT, |col| {
        col.distinct_for_population(population) as f64
    })
}

fn surviving_groups(distinct: f64, tuples: f64, rows: f64) -> f64 {
    let mut groups = distinct.min(tuples);
    if rows < tuples && groups > 0.0 {
        groups *= 1.0 - ((tuples - rows) / tuples).powf(tuples / groups);
    }
    groups.round_ties_even().min(rows).max(1.0)
}

#[derive(Clone, Copy)]
enum ScanOrder {
    Unordered,
    Complete,
    Prefix(f64),
    Distinct(f64),
}

fn reduce_cost(cost: &mut PlanCost, units: f64, rows: f64, adjacent: bool) {
    cost.execution += CPU_OPERATOR * units * cost.rows;
    cost.rows = rows;
    if !adjacent {
        cost.startup = cost.execution;
        cost.execution += CPU_TUPLE * rows;
    }
}

fn prefix_cost(cost: PlanCost, fraction: f64) -> f64 {
    cost.startup + (cost.execution - cost.startup) * fraction
}

/// Compare the complete DISTINCT paths. The sorted path only compares
/// neighboring keys. The cheapest unordered input must build a hash table
/// before returning any rows, even if its parent asks for a small prefix.
fn distinct_path(
    mut index: PlanCost,
    bitmap: PlanCost,
    heap: HeapEstimate,
    classes: f64,
    demand: f64,
) -> Option<AccessPathPlan> {
    // PostgreSQL pathnode.c add_path keeps the stronger path keys when both
    // costs compare equal, before fractional path selection for LIMIT.
    let sequential = PlanCost {
        rows: index.rows,
        execution: full_heap_work(heap),
        ..PlanCost::default()
    };
    let (mut unordered, path) = if bitmap.execution < sequential.execution {
        (bitmap, AccessPathPlan::Bitmap)
    } else {
        (sequential, AccessPathPlan::Sequential)
    };
    let groups = surviving_groups(classes, heap.rows as f64, index.rows);
    reduce_cost(&mut index, 1.0, groups, true);
    reduce_cost(&mut unordered, 1.0, groups, false);
    if index.execution <= unordered.execution * STD_FUZZ_FACTOR
        && index.startup <= unordered.startup * STD_FUZZ_FACTOR
    {
        return None;
    }
    let fraction = (demand / groups).min(1.0);
    (prefix_cost(unordered, fraction) < prefix_cost(index, fraction)).then_some(path)
}

/// PostgreSQL 18 costsize.c, in sequential-page units. A bitmap must collect
/// every matching key before visiting the first heap tuple. A plain index scan
/// can stop early and a correlated range can read consecutive heap pages.
fn scan_path(
    heap: HeapEstimate,
    selectivity: f64,
    demand: f64,
    order: ScanOrder,
    correlation: f64,
    index_only: bool,
) -> Option<AccessPathPlan> {
    let (mut index, bitmap) = access_costs(heap, selectivity, correlation, true, index_only);
    if let ScanOrder::Distinct(classes) = order {
        return distinct_path(index, bitmap, heap, classes, demand);
    }
    let ordered = !matches!(order, ScanOrder::Unordered);
    if let ScanOrder::Prefix(distinct) = order {
        let groups = surviving_groups(distinct, heap.rows as f64, index.rows);
        incremental_sort_cost(&mut index, demand, groups);
    }
    let matches = index.rows;
    let fraction = (demand / matches).min(1.0);
    let full_heap = full_heap_work(heap);
    let heap_cost = if ordered {
        let mut sorted = PlanCost {
            rows: matches,
            execution: full_heap,
            ..PlanCost::default()
        };
        sort_cost(&mut sorted, demand);
        sorted.execution
    } else {
        full_heap * fraction
    };
    let index = prefix_cost(index, fraction);
    let bitmap = prefix_cost(bitmap, fraction);
    if heap_cost < index && (ordered || heap_cost < bitmap) {
        Some(AccessPathPlan::Sequential)
    } else if !ordered && bitmap < index {
        Some(AccessPathPlan::Bitmap)
    } else {
        None
    }
}

pub(super) fn stages(
    block: &QueryBlockPlan,
    path: &uqa_sql::result::explain::RelationScan,
    reduction_input: Option<PlanCost>,
    groups: Option<f64>,
    cost: &mut PlanCost,
) -> super::nodes::ScanStages {
    let operation = reduction_input.map(|_| *cost);
    let input = reduction_input.unwrap_or(*cost);
    let sorted = (!path.sort_keys.is_empty()).then(|| {
        let demand = if block.locking.is_empty() && !block.with_ties {
            block.limit.as_ref().and_then(literal_count).map(|count| {
                count
                    + block
                        .offset
                        .as_ref()
                        .and_then(literal_count)
                        .unwrap_or_default()
            })
        } else {
            None
        };
        let demand = demand.unwrap_or(f64::INFINITY);
        if let Some(groups) = groups {
            incremental_sort_cost(cost, demand, groups);
        } else {
            sort_cost(cost, demand);
        }
        *cost
    });
    let locked = (!block.locking.is_empty()).then(|| {
        cost.execution += CPU_TUPLE * cost.rows;
        *cost
    });
    super::nodes::ScanStages {
        input,
        operation,
        sorted,
        locked,
    }
}

/// cost_incremental_sort pays the first prefix group's input and sort
/// startup before returning rows. Later groups share the same cost model.
fn incremental_sort_cost(cost: &mut PlanCost, demand: f64, groups: f64) {
    let rows = cost.rows.max(2.0);
    let input = (cost.execution - cost.startup) / groups;
    let mut group = PlanCost {
        rows: rows / groups,
        ..PlanCost::default()
    };
    sort_cost(&mut group, demand);
    cost.startup += input + group.startup;
    cost.execution = cost.startup
        + (group.execution - group.startup)
        + (group.execution + input) * (groups - 1.0)
        + CPU_TUPLE * (rows + 2.0 * groups);
}

/// PostgreSQL cost_tuplesort uses at least two tuples for both comparison
/// and extraction work. Only a positive bound can reduce the comparisons.
pub(super) fn sort_cost(cost: &mut PlanCost, demand: f64) {
    let rows = cost.rows.max(2.0);
    let comparisons = if demand > 0.0 {
        rows.min(2.0 * demand)
    } else {
        rows
    }
    .log2();
    cost.startup = cost.execution + 2.0 * CPU_OPERATOR * rows * comparisons;
    cost.execution = cost.startup + CPU_OPERATOR * rows;
}

pub(super) fn full_scan(
    table: &crate::cardinality::HeapColumns,
    current: u64,
    key: Option<&str>,
    index_only: bool,
) -> Result<PlanCost, SQLError> {
    let heap = table.estimate(current, key)?;
    let Some(key) = key else {
        return Ok(PlanCost {
            rows: heap.rows as f64,
            execution: heap.pages as f64 + CPU_TUPLE * heap.rows as f64,
            startup: 0.0,
            relations: 1,
        });
    };
    let correlation = table
        .statistics
        .local(key)
        .and_then(|sample| sample.correlation)
        .map_or(0.0, f64::from);
    Ok(access_costs(heap, 1.0, correlation, false, index_only).0)
}

/// A unique comparison visits one key. The same descent and heap fetch contribute to path selection and to the captured estimate.
pub(super) fn unique_lookup(
    table: &str,
    predicate: &ScalarExpr,
    current: u64,
    statistics: &dyn SourceStatistics,
    index_only: bool,
) -> Result<Option<PlanCost>, SQLError> {
    let Some((field, true)) = comparison(predicate) else {
        return Ok(None);
    };
    if !statistics
        .lookup_column(table, field)
        .is_some_and(|column| column.unique)
    {
        return Ok(None);
    }
    column_probe(statistics, table, current, field, index_only)
}

/// Price one exact probe of the selected key using its physical index and heap.
pub(super) fn column_probe(
    statistics: &dyn SourceStatistics,
    table: &str,
    current: u64,
    field: &str,
    index_only: bool,
) -> Result<Option<PlanCost>, SQLError> {
    Ok(statistics
        .heap_estimate(table, current, field)?
        .map(|heap| unique_probe(heap, index_only)))
}

pub(super) fn unique_probe(heap: HeapEstimate, index_only: bool) -> PlanCost {
    repeated_probe(heap, index_only, 1.0)
}

pub(crate) fn repeated_probe(heap: HeapEstimate, index_only: bool, loops: f64) -> PlanCost {
    scan_costs(
        heap,
        unique_selectivity(heap),
        0.0,
        true,
        index_only,
        loops.max(1.0),
    )
    .0
}

fn unique_selectivity(heap: HeapEstimate) -> f64 {
    1.0 / (heap.rows as f64).max(1.0)
}

fn access_costs(
    heap: HeapEstimate,
    selectivity: f64,
    correlation: f64,
    filtered: bool,
    index_only: bool,
) -> (PlanCost, PlanCost) {
    scan_costs(heap, selectivity, correlation, filtered, index_only, 1.0)
}

/// Cache-adjusted page visits over the entire set of lookups.
fn page_visits(pages: f64, lookups: f64) -> f64 {
    ((2.0 * pages * lookups) / (2.0 * pages + lookups))
        .ceil()
        .min(pages)
}

fn scan_costs(
    heap: HeapEstimate,
    selectivity: f64,
    correlation: f64,
    filtered: bool,
    index_only: bool,
    loops: f64,
) -> (PlanCost, PlanCost) {
    const DESCENT_COMPARISONS_PER_LEVEL: f64 = 50.0;
    const RANDOM_PAGE: f64 = 4.0;
    const CPU_INDEX_TUPLE: f64 = 0.005;
    let rows = heap.rows as f64;
    let pages = heap.pages as f64;
    let matches = (rows * selectivity).round_ties_even().max(1.0);
    let fetched = page_visits(pages, matches * loops);
    let per_page = if fetched >= 2.0 {
        RANDOM_PAGE - (RANDOM_PAGE - 1.0) * (fetched / pages).sqrt()
    } else {
        RANDOM_PAGE
    };
    // btcostestimate charges the descent once. Only a bitmap must
    // finish reading the index before it can return a row to LIMIT.
    let comparisons = rows.max(1.0).log2().ceil() * CPU_OPERATOR;
    let levels = DESCENT_COMPARISONS_PER_LEVEL * f64::from(heap.index_levels) * CPU_OPERATOR;
    let descent = comparisons + levels;
    let tree_pages = (selectivity * f64::from(heap.index_pages)).ceil().max(1.0);
    let comparison = if filtered { CPU_OPERATOR } else { 0.0 };
    // genericcostestimate and cost_index amortize index and heap I/O
    // separately. Each invocation still pays for its own tree descent.
    let visits_to_tree = if loops > 1.0 {
        page_visits(f64::from(heap.index_pages), tree_pages * loops)
    } else {
        tree_pages
    };
    let lookup = visits_to_tree * RANDOM_PAGE / loops + matches * (CPU_INDEX_TUPLE + comparison);
    let index_total = lookup + comparisons + levels;
    let bitmap_start = index_total + matches * 0.1 * CPU_OPERATOR;
    let bitmap_run = fetched * per_page + matches * (CPU_TUPLE + CPU_OPERATOR);
    // The bitmap path still has to visit its heap pages. An index-only
    // traversal can use VACUUM's visibility sample in both I/O bounds.
    let visits = |pages: f64| {
        if index_only {
            (pages * (1.0 - heap.visible_fraction)).ceil()
        } else {
            pages
        }
    };
    let random = visits(fetched) * RANDOM_PAGE / loops;
    let ordered = visits((selectivity * pages).ceil());
    let sequential = if ordered > 0.0 {
        RANDOM_PAGE + ordered - 1.0
    } else {
        0.0
    };
    let index_pages = random + correlation.powi(2) * (sequential - random);
    // cost_index separates the access method's startup charge from its
    // run cost before accumulating heap visits and tuple work.
    let run = index_total - descent + index_pages + matches * CPU_TUPLE;
    (
        PlanCost {
            rows: matches,
            relations: 1,
            startup: descent,
            execution: descent + run,
        },
        PlanCost {
            rows: matches,
            relations: 1,
            startup: bitmap_start,
            execution: bitmap_start + bitmap_run,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_sql::{ast::ColumnDef, ColumnType};

    #[test]
    fn sort_minimum_and_limit_affect_work_without_changing_cardinality() {
        let sorted = |rows, demand| {
            let mut cost = PlanCost {
                rows,
                ..PlanCost::default()
            };
            sort_cost(&mut cost, demand);
            assert_eq!(cost.rows, rows);
            (cost.startup, cost.execution)
        };
        let full = f64::INFINITY;
        assert_eq!(sorted(1.0, full), sorted(2.0, full));
        assert_eq!(sorted(8.0, 0.0), sorted(8.0, full));
        assert!(sorted(8.0, 1.0).0 < sorted(8.0, full).0);
    }

    #[test]
    fn btree_startup_and_run_charges_round_like_postgresql_at_half_cents() {
        let columns = [ColumnDef::nullable("id", ColumnType::Integer)];
        let heap = HeapEstimate::from_columns(&columns, 96, Some((96, 8)), "id").unwrap();
        for (matches, expected) in [(3.0, "8.20"), (15.0, "9.41")] {
            let (index, _) = access_costs(heap, matches / 95.0, 1.0, true, true);
            assert_eq!(format!("{:.2}", index.execution), expected);
        }
    }

    #[test]
    fn one_sided_range_uses_prefix_work_and_the_sampled_population() {
        let columns = [
            ColumnDef::nullable("k", ColumnType::Integer),
            ColumnDef::nullable("n", ColumnType::Integer),
        ];
        let fresh = HeapEstimate::from_columns(&columns, 5, None, "k").unwrap();
        assert_eq!((fresh.rows, fresh.pages), (2260, 10));
        assert!(!fresh.sampled);
        let range = |heap, demand| {
            scan_path(
                heap,
                INEQUALITY_SELECTIVITY,
                demand,
                ScanOrder::Unordered,
                0.0,
                false,
            )
        };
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
        let one = |heap: HeapEstimate| {
            scan_path(
                heap,
                1.0 / heap.rows as f64,
                f64::INFINITY,
                ScanOrder::Unordered,
                0.0,
                false,
            )
        };
        assert!(one(fresh).is_none());
        assert!(scan_path(fresh, DEFAULT_EQ_SEL, 1.0, ScanOrder::Unordered, 0.0, false).is_none());
        assert!(matches!(
            scan_path(
                fresh,
                DEFAULT_EQ_SEL,
                f64::INFINITY,
                ScanOrder::Unordered,
                0.0,
                false
            ),
            Some(AccessPathPlan::Bitmap)
        ));
        assert!(matches!(one(analyzed), Some(AccessPathPlan::Sequential)));
    }
    #[test]
    fn selected_sequential_estimates_use_the_same_page_and_tuple_charges_in_both_operand_orders() {
        use crate::plan_cost::{PlanCostEstimator, RelationStats};
        struct Sample(HeapEstimate);
        impl SourceStatistics for Sample {
            fn relation_statistics(&self, _: &str) -> Option<RelationStats> {
                Some(RelationStats {
                    row_count: self.0.rows,
                    ..RelationStats::default()
                })
            }
            fn heap_estimate(
                &self,
                _: &str,
                rows: u64,
                field: &str,
            ) -> Result<Option<HeapEstimate>, SQLError> {
                assert_eq!(field, "k");
                assert_eq!(rows, self.0.rows);
                Ok(Some(self.0))
            }
        }
        let columns = [ColumnDef::nullable("k", ColumnType::Integer)];
        for (rows, pages) in [(80, 1), (256, 2)] {
            let heap =
                HeapEstimate::from_columns(&columns, rows, Some((rows, pages)), "k").unwrap();
            assert!(matches!(
                scan_path(
                    heap,
                    1.0 / rows as f64,
                    f64::INFINITY,
                    ScanOrder::Unordered,
                    0.0,
                    false
                ),
                Some(AccessPathPlan::Sequential)
            ));
            let statistics = Sample(heap);
            let estimator = PlanCostEstimator::new(&statistics);
            for (lhs, rhs) in [
                (
                    ScalarExpr::Column("k".into()),
                    ScalarExpr::Literal(uqa_core::Value::Int(42)),
                ),
                (
                    ScalarExpr::Literal(uqa_core::Value::Int(42)),
                    ScalarExpr::Column("k".into()),
                ),
            ] {
                let predicate = ScalarExpr::Binary {
                    op: BinaryOp::Equal,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                };
                let cost = estimator
                    .table_path("items", Some(&predicate), false, None)
                    .unwrap();
                assert_eq!(cost.execution, full_heap_work(heap));
                assert_eq!(cost.startup, 0.0);
            }
        }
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
        let ordered = |heap| scan_path(heap, 0.9, f64::INFINITY, ScanOrder::Complete, 1.0, false);
        assert!(matches!(ordered(before), Some(AccessPathPlan::Sequential)));
        assert!(ordered(after).is_none());
    }
}
