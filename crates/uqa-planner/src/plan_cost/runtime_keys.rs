//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Account for the once-per-statement key producer and per-outer-row index operations.

use super::{
    Capture, OperatorKind, PlanCost, PlanCostEstimator, PlanCostInput, QueryBlockPlan, SQLError,
    Scope, SourcePlan,
};
use uqa_sql::catalog::index::lookup::SubqueryKeys;

/// A local equality can consume the full heap or probe the unique key. Both
/// paths apply the predicate to the rows they fetch.
pub(crate) struct KeyScan {
    pub cost: PlanCost,
    pub sequential: bool,
}

pub(crate) fn heap_key_scan(
    statistics: &dyn super::SourceStatistics,
    table: &str,
    predicate: &uqa_sql::ScalarExpr,
    current: u64,
    control: &super::ProductionControl<'_>,
) -> Result<Option<KeyScan>, SQLError> {
    let Some((column, operand)) =
        uqa_sql::catalog::index::lookup::EqualityDomain::input_equality(predicate)
    else {
        return Ok(None);
    };
    let Some(field) = crate::cardinality::scalar_column(column) else {
        return Ok(None);
    };
    let Some(key) = statistics.lookup_column(table, field).filter(|k| k.unique) else {
        return Ok(None);
    };
    // Cost a parameterized access path even before binding. The estimate
    // does not authorize a rewrite that relies on at most one result.
    if (!matches!(operand, uqa_sql::ScalarExpr::Param(_))
        && !key.domain.accepts_input(operand, &[], control)?)
        || !statistics
            .local_access_estimate(table, predicate)
            .is_some_and(|access| access.paradigm == crate::AccessParadigm::Relational)
    {
        return Ok(None);
    }
    let Some(heap) = statistics.heap_estimate(table, current, field)? else {
        return Ok(None);
    };
    Ok(Some(key_scan(heap, 0.0, false)))
}

/// Residual expressions run once per visited tuple. A unique probe visits
/// at most one tuple, whereas a heap scan must inspect the entire relation.
fn key_scan(heap: crate::cardinality::HeapEstimate, residual: f64, covering: bool) -> KeyScan {
    let mut cost = super::limited_scan::unique_probe(heap, covering);
    cost.execution += residual * cost.rows;
    let work = super::limited_scan::full_heap_work(heap) + residual * heap.rows as f64;
    let sequential = work < cost.execution;
    if sequential {
        cost.execution = work;
        cost.startup = 0.0;
    }
    KeyScan { cost, sequential }
}

pub(crate) fn heap_join_scan(
    statistics: &dyn super::SourceStatistics,
    table: &str,
    current: u64,
    predicate: Option<&uqa_sql::ScalarExpr>,
    control: &super::ProductionControl<'_>,
) -> Result<Option<PlanCost>, SQLError> {
    match predicate {
        Some(filter) => {
            Ok(heap_key_scan(statistics, table, filter, current, control)?.map(|scan| scan.cost))
        }
        None => statistics
            .heap_columns(table)?
            .map(|heap| super::limited_scan::full_scan(&heap, current, None, false))
            .transpose(),
    }
}

/// Price a unique equality on the inner side of an ordinary inner join.
/// PostgreSQL uses the inner join's equality selectivity for both estimates
/// in compute_semi_anti_join_factors. The mean match count is consequently
/// the inner population. The parameterized path itself returns one row.
pub(crate) fn probe_work(outer: f64, population: f64, probe: PlanCost) -> f64 {
    let population = population.max(1.0);
    let matched = (outer / population).round_ties_even();
    let missed = outer - matched;
    let fraction = match_fraction(population);
    // final_cost_nestloop charges the first partial scan even when the
    // estimated match count rounds to zero. An indexed miss costs a single
    // tuple of run work but contributes no tuple to the join.
    let run = probe.execution - probe.startup;
    let visits = matched.max(1.0) * fraction + missed / probe.rows;
    outer * probe.startup + visits * run + matched * probe.rows * fraction * super::CPU_TUPLE
}

/// A single outer tuple requires one complete inner path in the cost model.
/// A unique equality charges comparisons up to the first match. A miss or
/// a non-unique equality examines every pair (costsize.c, final_cost_nestloop).
pub(crate) fn nested_scan_work(
    outer: f64,
    inner: f64,
    selectivity: f64,
    keys: usize,
    unique: bool,
) -> f64 {
    let scans = if unique {
        let matched = (outer * selectivity).round_ties_even();
        outer - matched + matched * match_fraction(inner)
    } else {
        outer
    };
    scans * inner * (super::CPU_TUPLE + keys as f64 * super::CPU_OPERATOR)
}

fn match_fraction(population: f64) -> f64 {
    2.0 / (population.max(1.0) + 1.0)
}

/// For a single expected outer tuple there is no inner rescan or spool.
/// Prefer the streaming path when its total ties the blocking hash path
/// and its startup is cheaper, retaining an even cheaper index probe.
pub(crate) fn prefer_nested_scan(scan: f64, hash: f64, index: f64) -> bool {
    scan <= hash * super::STD_FUZZ_FACTOR && scan <= index
}

/// Keep the cheaper build input fixed from enumeration through execution.
pub(crate) fn hash_strategy(
    left_rows: f64,
    right_rows: f64,
) -> uqa_sql::plan::JoinExecutionStrategy {
    use uqa_sql::plan::JoinExecutionStrategy;
    if left_rows < right_rows {
        JoinExecutionStrategy::HashBuildLeft
    } else {
        JoinExecutionStrategy::Hash
    }
}

/// Compare hash alternatives in SQL input order, applying each uniqueness
/// proof to the side that actually builds or probes the hash table.
pub(crate) fn hash_alternative(
    inputs: [f64; 2],
    unique: [bool; 2],
    rows: f64,
    selectivity: f64,
    keys: usize,
) -> (uqa_sql::plan::JoinExecutionStrategy, PlanCost) {
    let strategy = hash_strategy(inputs[0], inputs[1]);
    let build = usize::from(!strategy.inner_is_left());
    let probe = 1 - build;
    (
        strategy,
        hash_work(
            inputs[build],
            inputs[probe],
            rows,
            selectivity,
            keys,
            [unique[build], unique[probe]],
        ),
    )
}

/// Cost a hash join in the same page and tuple units as the participating scans.
/// As in costsize.c, the build completes before the first output. Each side
/// hashes its keys. Successful probes compare half a bucket on average and
/// unmatched probes on a unique build compare five percent of a bucket.
pub(crate) fn hash_work(
    build: f64,
    probe: f64,
    mut rows: f64,
    selectivity: f64,
    keys: usize,
    [unique_build, unique_probe]: [bool; 2],
) -> PlanCost {
    if unique_build {
        rows = rows.min(probe);
    }
    if unique_probe {
        rows = rows.min(build);
    }
    rows = rows.round_ties_even().max(1.0);
    let hashing = keys as f64 * super::CPU_OPERATOR;
    let startup = build * (hashing + super::CPU_TUPLE);
    let bucket = (build * selectivity).round_ties_even().max(1.0);
    let (matches, comparisons) = if unique_build || build <= 1.0 {
        let matches = (probe * selectivity).round_ties_even();
        (matches, 0.5 * matches * bucket + 0.05 * (probe - matches))
    } else {
        (rows, 0.5 * probe * bucket)
    };
    PlanCost {
        startup,
        execution: startup + hashing * (probe + comparisons) + matches * super::CPU_TUPLE,
        rows,
        relations: 0,
    }
}

/// A stable, independent key matched to the local column's equality domain.
pub(crate) struct RuntimeKey<'t, 'q> {
    field: &'t str,
    keys: SubqueryKeys,
    query: &'q super::QueryPlan,
    pub scan: Option<KeyScan>,
}

pub(crate) fn runtime_key<'t, 'q>(
    statistics: &dyn super::SourceStatistics,
    block: &'q QueryBlockPlan,
    name: &str,
    terms: &'t [uqa_sql::ScalarExpr],
    control: &super::ProductionControl<'_>,
) -> Result<Option<RuntimeKey<'t, 'q>>, SQLError> {
    SubqueryKeys::find_usable(terms, control, |field, keys| {
        let Some(column) = statistics
            .lookup_column(name, field)
            .filter(|column| column.unique)
        else {
            return Ok(None);
        };
        let Some(query) = block.subqueries.get(keys.slot()) else {
            return Ok(None);
        };
        if statistics.subquery_key_domain(query, control)? != Some(column.domain) {
            return Ok(None);
        }
        let scan = match keys {
            SubqueryKeys::Scalar(_) => {
                scalar_key_scan(statistics, block, name, terms, (field, keys), control)?
            }
            SubqueryKeys::Membership(_) => None,
        };
        Ok(Some(RuntimeKey {
            field,
            keys,
            query,
            scan,
        }))
    })
}

fn scalar_key_scan(
    statistics: &dyn super::SourceStatistics,
    block: &QueryBlockPlan,
    name: &str,
    terms: &[uqa_sql::ScalarExpr],
    key: (&str, SubqueryKeys),
    control: &super::ProductionControl<'_>,
) -> Result<Option<KeyScan>, SQLError> {
    let Some(rows) = statistics.relation_row_count(name) else {
        return Ok(None);
    };
    let Some(heap) = statistics.heap_estimate(name, rows, key.0)? else {
        return Ok(None);
    };
    let mut extra = 0.0;
    for term in terms {
        control.check()?;
        if SubqueryKeys::predicate(term) != Some(key) {
            extra += uqa_sql::routines::inlining::evaluation_cost_with_control(
                term,
                statistics.cost_routines(),
                control,
            )?;
        }
    }
    let covering = super::limited_scan::covering_access(block, statistics, heap, key.0, control)?;
    Ok(Some(key_scan(heap, extra * super::CPU_OPERATOR, covering)))
}

impl PlanCostEstimator<'_, '_> {
    pub(super) fn runtime_source<'p>(
        &self,
        block: &'p QueryBlockPlan,
        source: &'p SourcePlan,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<Option<(PlanCost, Option<usize>)>, SQLError> {
        if crate::optimizer::contains_planned_join(source, &self.control)? {
            return self
                .placed_join(block, source, scope, capture)
                .map(|cost| cost.map(|value| (value, None)));
        }
        self.subquery_access(block, source, scope, capture)
    }

    fn subquery_access<'p>(
        &self,
        block: &'p QueryBlockPlan,
        source: &'p SourcePlan,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<Option<(PlanCost, Option<usize>)>, SQLError> {
        let SourcePlan::Table {
            name,
            executable_query: None,
            column_aliases,
            ..
        } = source
        else {
            return Ok(None);
        };
        let Some(predicate) = &block.r#where else {
            return Ok(None);
        };
        if matches!(block.access, uqa_sql::plan::AccessPathPlan::Sequential) {
            let scan = Capture::node(capture, PlanCostInput::Source(source), || {
                self.table_path(name, Some(predicate), false, capture)
            })?;
            return Ok(Some((scan, None)));
        }
        if !column_aliases.is_empty()
            || scope.and_then(|scope| scope.resolve(name)).is_some()
            || SubqueryKeys::first_in_filter(predicate, &self.control)?.is_none()
        {
            return Ok(None);
        }
        let Some(placed) = self
            .statistics
            .placed_filters(block, source, &self.control)?
        else {
            return Ok(None);
        };
        let Some(terms) = source
            .visible_qualifier()
            .and_then(|name| placed.local.get(name))
        else {
            return Ok(None);
        };
        let Some(RuntimeKey {
            field,
            keys,
            query: inner,
            scan,
        }) = runtime_key(self.statistics, block, name, terms, &self.control)?
        else {
            return Ok(None);
        };
        let child = self.query(inner, scope, capture)?;
        let keys_estimate = match keys {
            SubqueryKeys::Scalar(_) => 1.0,
            SubqueryKeys::Membership(_) => child.rows,
        };
        let mut outer = Capture::node(capture, PlanCostInput::Source(source), || {
            if keys_estimate > uqa_sql::catalog::index::lookup::MAX_MEMBERSHIP_PROBES as f64 {
                return self.table_path(name, block.r#where.as_ref(), true, capture);
            }
            self.scan_statistics(name, None, capture)?;
            let probe = scan.map(|choice| choice.cost);
            let mut estimate = probe.unwrap_or_else(|| {
                let execution = self.unary(OperatorKind::IndexScan, keys_estimate)
                    + self.unary(OperatorKind::Filter, keys_estimate);
                PlanCost {
                    rows: keys_estimate,
                    execution,
                    startup: execution,
                    relations: 1,
                }
            });
            for term in terms {
                if SubqueryKeys::predicate(term) == Some((field, keys)) {
                    continue;
                }
                let stats = super::RelationStats::default();
                if probe.is_some() {
                    // The probe already pays for evaluating this term on every visited tuple.
                    self.apply_selectivity(&mut estimate, term, &stats)?;
                } else {
                    self.filter(&mut estimate, Some(term), &stats)?;
                }
            }
            self.filter(
                &mut estimate,
                placed.residual.as_deref(),
                &super::RelationStats::default(),
            )?;
            Ok(estimate)
        })?;
        outer.startup += child.execution;
        outer.add_child(child);
        Ok(Some((outer, Some(keys.slot()))))
    }

    pub(super) fn join_input(
        &self,
        source: &SourcePlan,
        name: &str,
        filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
        predicate: Option<&uqa_sql::ScalarExpr>,
        capture: Option<&Capture<'_, '_>>,
    ) -> Result<PlanCost, SQLError> {
        let local = uqa_sql::semantics::source_filters::qualifier_filter_with_control(
            filters,
            source.visible_qualifier().expect("table qualifier"),
            &self.control,
        )?;
        if filters.is_some() {
            if let Some(current) = self.statistics.relation_row_count(name) {
                if let Some(estimate) = heap_join_scan(
                    self.statistics,
                    name,
                    current,
                    local.as_deref(),
                    &self.control,
                )? {
                    return Ok(estimate);
                }
            }
        }
        self.table_path(name, local.as_deref().or(predicate), true, capture)
    }

    fn placed_join<'p>(
        &self,
        block: &'p QueryBlockPlan,
        source: &'p SourcePlan,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<Option<PlanCost>, SQLError> {
        if block.r#where.is_none() {
            let local = uqa_sql::plan::source_projection::QualifierFilters::new();
            return self
                .source(source, None, scope, capture, Some(&local))
                .map(Some);
        }
        let filters = self
            .statistics
            .placed_filters(block, source, &self.control)?;
        let Some(filters) = filters else {
            return Ok(None);
        };
        let cost = self.source(
            source,
            filters.residual.as_deref(),
            scope,
            capture,
            Some(&filters.local),
        )?;
        Ok(Some(cost))
    }

    /// As in get_loop_count, the estimated repetition of an index path
    /// depends on the base inputs supplying its parameters. Earlier joins
    /// can reduce the number of calls without changing the per-call price.
    fn parameter_input_rows(
        &self,
        outer: &SourcePlan,
        predicate: Option<&uqa_sql::ScalarExpr>,
        filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
        fallback: f64,
    ) -> Result<f64, SQLError> {
        let Some(predicate) = predicate else {
            return Ok(fallback);
        };
        if !matches!(outer, SourcePlan::Join { .. }) {
            return Ok(fallback);
        }
        let mut rows: Option<f64> = None;
        uqa_sql::semantics::visit_filter_parts_with_control(
            predicate,
            &self.control,
            &mut |part| {
                if let uqa_sql::ScalarExpr::Binary {
                    op: super::BinaryOp::Equal,
                    lhs,
                    rhs,
                } = part
                {
                    for expr in [lhs, rhs] {
                        let Some(alias) = expr.reference_qualifier() else {
                            continue;
                        };
                        let Some(SourcePlan::Table {
                            name,
                            executable_query: None,
                            ..
                        }) = outer.visible_source(alias)
                        else {
                            continue;
                        };
                        let Some(current) = self.statistics.relation_row_count(name) else {
                            continue;
                        };
                        let filter =
                            uqa_sql::semantics::source_filters::qualifier_filter_with_control(
                                filters,
                                alias,
                                &self.control,
                            )?;
                        if let Some(path) = heap_join_scan(
                            self.statistics,
                            name,
                            current,
                            filter.as_deref(),
                            &self.control,
                        )? {
                            rows = Some(rows.map_or(path.rows, |n| n.min(path.rows)));
                        }
                    }
                }
                Ok(())
            },
        )?;
        Ok(rows.unwrap_or(fallback))
    }

    pub(super) fn index_join<'p>(
        &self,
        mut outer: PlanCost,
        join: &'p SourcePlan,
        inner_column: u16,
        filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        let SourcePlan::Join {
            left, right, on, ..
        } = join
        else {
            return Err(SQLError::Internal("expected index join".into()));
        };
        let inner = right.as_ref();
        let SourcePlan::Table { name, .. } = inner else {
            return Err(SQLError::Internal("index join requires a table".into()));
        };
        let current = self.statistics.relation_row_count(name);
        let mut population = None;
        let probe = Capture::node(capture, PlanCostInput::Source(inner), || {
            if let (Some(rows), Some(declaration)) = (current, self.statistics.heap_columns(name)?)
            {
                let key = declaration
                    .columns
                    .get(usize::from(inner_column))
                    .ok_or_else(|| {
                        SQLError::Internal("join key outside inner declaration".into())
                    })?;
                if let Some(heap) = self.statistics.heap_estimate(name, rows, &key.name)? {
                    let loops =
                        self.parameter_input_rows(left, on.as_ref(), filters, outer.rows)?;
                    population = Some(heap.rows as f64);
                    return Ok(super::limited_scan::repeated_probe(heap, false, loops));
                }
            }
            let size = current.map_or(super::DEFAULT_ROWS, |rows| rows as f64);
            let execution = self
                .costs
                .estimate_join(OperatorKind::IndexJoin, 1.0, size)
                .total();
            Ok(PlanCost {
                rows: 1.0,
                startup: execution,
                execution,
                relations: 1,
            })
        })?;
        outer.startup += probe.startup.min(outer.rows * probe.execution);
        outer.execution += match population {
            Some(rows) => probe_work(outer.rows, rows, probe),
            None => outer.rows * (probe.execution + super::CPU_TUPLE),
        };
        outer.relations += probe.relations;
        Ok(outer)
    }
}
