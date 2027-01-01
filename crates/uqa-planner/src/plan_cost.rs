//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relational execution and replanning costs in the shared physical cost units.

use uqa_core::memory::ProductionControl;
use uqa_sql::catalog::extensions::{models::SelectedModelAccess, BoundModelScan, ModelChoice};
use uqa_sql::SQLError;

mod limited_scan;
mod merge;
pub(crate) use merge::merge_path;
pub mod nodes;
pub(crate) use limited_scan::choose_scan;
mod runtime_keys;
pub(crate) use limited_scan::repeated_probe;
pub(crate) use runtime_keys::{
    hash_alternative, hash_strategy, hash_work, heap_join_scan, heap_key_scan, nested_scan_work,
    prefer_nested_scan, probe_work, runtime_key,
};
mod scope;
use nodes::{Capture, PlanCostInput};
use scope::{Definition, Definitions, Namespace, ProducerState};

#[cfg(test)]
mod tests;

type Scope<'p, 's> = Option<Namespace<'p, 's>>;

use uqa_core::Value;
use uqa_sql::ast::{BinaryOp, JoinKind, SetOpKind};
use uqa_sql::ScalarExpr;

use crate::{
    CTEPlan, CTEPlanBody, CardinalityEstimator, CommandPlan, ComputePlan, CostEstimator,
    JoinExecutionStrategy, OperatorKind, QueryBlockPlan, QueryPlan, RelationStats, RelationalPlan,
    SourcePlan, SourceStatistics, UnifiedPlan,
};

const DEFAULT_ROWS: f64 = 1_000.0;
const DEFAULT_NUM_DISTINCT: f64 = 200.0;
const CPU_TUPLE: f64 = 0.01;
const CPU_OPERATOR: f64 = 0.0025;
// PostgreSQL pathnode.c compares paths within this factor on secondary criteria.
const STD_FUZZ_FACTOR: f64 = 1.01;

/// A histogram needs an endpoint. An inequality over an unbound parameter
/// uses the generic selectivity, so its only input is the population.
pub(crate) fn scan_statistics(
    source: &dyn SourceStatistics,
    table: &str,
    predicate: Option<&ScalarExpr>,
) -> Option<RelationStats> {
    if predicate.is_some_and(|expr| uqa_sql::retrieval::parameterized_range_column(expr).is_none())
    {
        source.relation_statistics(table)
    } else {
        source.relation_row_count(table).map(RelationStats::new)
    }
}

/// Work required by one executable plan, independent of a particular invocation.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlanCost {
    pub rows: f64,
    pub execution: f64,
    /// Work required before this plan can emit its first row.
    pub startup: f64,
    pub relations: usize,
}

impl PlanCost {
    /// Charge the per-relation planner work in the same units as scalar evaluation.
    pub fn including_planning(self, costs: &CostEstimator) -> f64 {
        self.execution + 1_000.0 * costs.coefficients.filter_per_row * (self.relations + 1) as f64
    }

    pub(crate) fn full_sort_estimate(estimate: &mut uqa_sql::result::explain::ExplainPlanEstimate) {
        let mut path = Self {
            execution: estimate.total,
            rows: estimate.rows,
            ..Self::default()
        };
        limited_scan::sort_cost(&mut path, 0.0);
        estimate.startup = path.startup;
        estimate.total = path.execution;
    }

    fn add_child(&mut self, child: Self) {
        self.execution += child.execution;
        self.relations += child.relations;
    }
}

/// Costs relational operators without evaluating functions or executing query children.
pub struct PlanCostEstimator<'a, 'c> {
    statistics: &'a dyn SourceStatistics,
    scan: Option<(
        &'a uqa_sql::result::explain::RelationScan,
        &'a uqa_sql::RowSchema,
    )>,
    costs: CostEstimator,
    cardinality: CardinalityEstimator,
    control: ProductionControl<'c>,
}

impl<'a> PlanCostEstimator<'a, 'static> {
    pub fn new(statistics: &'a dyn SourceStatistics) -> Self {
        Self {
            statistics,
            scan: None,
            costs: CostEstimator::default(),
            cardinality: CardinalityEstimator::new(),
            control: ProductionControl::uncontrolled(),
        }
    }

    pub(crate) fn with_scan(
        mut self,
        scan: Option<(
            &'a uqa_sql::result::explain::RelationScan,
            &'a uqa_sql::RowSchema,
        )>,
    ) -> Self {
        self.scan = scan;
        self
    }

    pub fn estimate(&self, plan: &UnifiedPlan) -> PlanCost {
        self.estimate_with_control(plan, &ProductionControl::uncontrolled())
            .expect("ordinary plan cost estimation")
    }

    pub fn estimate_with_control(
        &self,
        plan: &UnifiedPlan,
        control: &ProductionControl<'_>,
    ) -> Result<PlanCost, SQLError> {
        self.estimate_captured(plan, control, None)
    }

    /// Capture native query/source costs during the same lexical traversal used for the root estimate.
    pub fn estimate_nodes_with_control<'p>(
        &self,
        plan: &'p UnifiedPlan,
        control: &ProductionControl<'_>,
    ) -> Result<nodes::PlanCostTree<'p>, SQLError> {
        self.estimate_physical_nodes(plan, None, control)
    }

    pub(crate) fn estimate_physical_nodes<'p>(
        &self,
        plan: &'p UnifiedPlan,
        joins: Option<&[uqa_sql::result::explain::JoinInput]>,
        control: &ProductionControl<'_>,
    ) -> Result<nodes::PlanCostTree<'p>, SQLError> {
        control.check()?;
        let capture = Capture::new(*control, joins);
        let cost = self.estimate_captured(plan, control, Some(&capture))?;
        let tree = capture.finish(cost)?;
        match joins {
            Some(inputs) => tree.project_join_inputs(self.statistics, inputs, control),
            None => Ok(tree),
        }
    }

    fn estimate_captured<'p>(
        &self,
        plan: &'p UnifiedPlan,
        control: &ProductionControl<'_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        let estimator = self.with_control(control);
        estimator.control.check()?;
        match plan {
            UnifiedPlan::Query(query) => estimator.query(query, None, capture),
            UnifiedPlan::Command(command) => estimator.command(command, None, capture),
        }
    }
}

impl<'a> PlanCostEstimator<'a, '_> {
    fn with_control<'c>(&self, control: &ProductionControl<'c>) -> PlanCostEstimator<'a, 'c> {
        PlanCostEstimator {
            statistics: self.statistics,
            scan: self.scan,
            costs: self.costs.clone(),
            cardinality: CardinalityEstimator::new(),
            control: *control,
        }
    }

    /// Both children have already been optimized. Cost each retained
    /// access with the actual join operator and the estimated outer rows.
    pub(crate) fn lateral_model_access(
        &self,
        join: &SourcePlan,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(BoundModelScan, ModelChoice)>, SQLError> {
        let SourcePlan::Join {
            left,
            right,
            kind,
            strategy,
            on,
            using,
            natural,
            lateral: true,
            ..
        } = join
        else {
            return Ok(None);
        };
        let Some((target, choice)) = crate::optimizer::models::source_access(right) else {
            return Ok(None);
        };
        if choice.alternatives().len() == 1 {
            return Ok(None);
        }
        let estimator = self.with_control(control);
        let left = estimator.source(left, None, None, None, None)?;
        let operator = join_operator(*kind, *strategy, on.as_ref(), using.is_some() || *natural);
        // Selectivity changes only the output row count, after join work.
        // Retain the stable source order on equal execution costs.
        let mut winner = 0;
        let mut best = f64::INFINITY;
        for (index, access) in choice.alternatives().iter().enumerate() {
            control.check()?;
            let cost = estimator.join_cost(
                *kind,
                operator,
                Some(access.costs.rescan.get()),
                left,
                model_cost(access),
                1.,
            );
            if cost.execution < best {
                winner = index;
                best = cost.execution;
            }
        }
        if winner == choice.index() {
            return Ok(None);
        }
        Ok(Some((target, choice.choose(winner)?)))
    }

    /// Compare the work of a direct predicate with building and probing hash keys for the same inputs.
    pub(crate) fn prefer_nested_loop(
        &self,
        kind: JoinKind,
        left: &SourcePlan,
        right: &SourcePlan,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        // PostgreSQL requires a hash or merge path for a FULL JOIN with join keys.
        if kind == JoinKind::Full {
            return Ok(false);
        }
        let estimator = self.with_control(control);
        let left = estimator
            .source(left, None, None, None, None)?
            .rows
            .max(1.0);
        let right = estimator
            .source(right, None, None, None, None)?
            .rows
            .max(1.0);
        let hash = if kind == JoinKind::Inner {
            OperatorKind::HashJoinInner
        } else {
            OperatorKind::HashJoinOuter
        };
        Ok(estimator
            .costs
            .estimate_join(OperatorKind::NestedLoopJoin, left, right)
            .total()
            < estimator.costs.estimate_join(hash, left, right).total())
    }

    fn unary(&self, kind: OperatorKind, rows: f64) -> f64 {
        self.costs.estimate_unary(kind, rows).total()
    }

    fn producer<'p>(
        &self,
        definition: Definition<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        self.control.check()?;
        match definition.state() {
            ProducerState::Estimated(cost) => return Ok(cost),
            ProducerState::Estimating => {
                return Ok(PlanCost {
                    rows: DEFAULT_ROWS,
                    ..PlanCost::default()
                })
            }
            ProducerState::Unestimated => {}
        }
        definition.set_state(ProducerState::Estimating);
        let scope = definition.namespace();
        let cost = Capture::at_parent(capture, definition.parent(), || {
            match &definition.plan().body {
                CTEPlanBody::Query(query) => self.query(query, scope, capture),
                CTEPlanBody::Command(command) => self.command(command, scope, capture),
            }
        })?;
        definition.set_state(ProducerState::Estimated(cost));
        Ok(cost)
    }

    fn finish_definitions<'p>(
        &self,
        definitions: &Definitions<'p, '_>,
        order: &[usize],
        cost: &mut PlanCost,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<(), SQLError> {
        for index in order {
            self.control.check()?;
            let definition = definitions.definition(*index);
            if definition.plan().body.modifies_data() {
                self.producer(definition, capture)?;
            }
        }
        for state in definitions.states() {
            self.control.check()?;
            if let ProducerState::Estimated(producer) = state {
                cost.startup += producer.startup;
                cost.add_child(producer);
            }
        }
        Ok(())
    }

    fn query<'p>(
        &self,
        query: &'p QueryPlan,
        outer: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        Capture::node(capture, PlanCostInput::Query(query), || {
            self.query_cost(query, outer, capture)
        })
    }

    fn query_cost<'p>(
        &self,
        query: &'p QueryPlan,
        outer: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        self.control.check()?;
        let order =
            uqa_sql::semantics::reachable_query_cte_order_with_control(query, self.control)?;
        let definitions =
            Definitions::new(&query.ctes, outer, Capture::parent(capture), self.control)?;
        let scope = definitions.namespace();
        let mut cost = match &query.root {
            RelationalPlan::QueryBlock(block) => self.block(block, scope, capture)?,
            RelationalPlan::Values { rows, subqueries } => {
                let mut cost = self.values(rows);
                self.subqueries(&mut cost, subqueries, scope, capture)?;
                cost
            }
            RelationalPlan::SetOp {
                kind,
                all,
                left,
                right,
                order_by,
                limit,
                offset,
                subqueries,
                ..
            } => {
                let mut left = self.query(left, scope, capture)?;
                let right = self.query(right, scope, capture)?;
                let input_rows = left.rows + right.rows;
                left.add_child(right);
                left.rows = match kind {
                    SetOpKind::Union => input_rows,
                    SetOpKind::Intersect => left.rows.min(right.rows),
                    SetOpKind::Except => left.rows,
                };
                if !all || !matches!(kind, SetOpKind::Union) {
                    left.execution += self.unary(OperatorKind::HashAggregate, input_rows);
                    left.startup = left.execution;
                }
                self.subqueries(&mut left, subqueries, scope, capture)?;
                self.finish(
                    &mut left,
                    !order_by.is_empty(),
                    limit.as_deref(),
                    offset.as_deref(),
                );
                left
            }
        };
        self.finish_definitions(&definitions, &order, &mut cost, capture)?;
        Ok(cost)
    }

    fn target_units(
        &self,
        block: &QueryBlockPlan,
        layout: Option<&uqa_sql::result::explain::ScanLayout>,
    ) -> Result<f64, SQLError> {
        let evaluation = |expr: &ScalarExpr| {
            uqa_sql::routines::inlining::evaluation_cost_with_control(
                expr,
                self.statistics.cost_routines(),
                &self.control,
            )
        };
        let mut units = 0.0;
        for projection in &block.projections {
            units += evaluation(&projection.expr)?;
        }
        if let Some(layout) = layout {
            for key in layout.extra.iter() {
                let term = block.order_by.get(key.order).ok_or_else(|| {
                    SQLError::Internal("EXPLAIN sort target lost its order term".into())
                })?;
                units += evaluation(&term.expr)?;
            }
        }
        Ok(units)
    }

    fn block<'p>(
        &self,
        block: &'p QueryBlockPlan,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        self.control.check()?;
        let mut prepaid = None;
        let scan = self.scan.map(|(path, _)| path).filter(|_| {
            Capture::parent(capture) == Some(0)
                && (block.projects_input() || block.reduces_scan())
                && block.subqueries.is_empty()
        });
        let mut cost = match &block.from {
            Some(source) => {
                if let Some(path) = scan {
                    Capture::node(capture, PlanCostInput::Source(source), || {
                        self.physical_scan(source, block.r#where.as_ref(), path, capture)
                    })?
                } else if let Some((cost, slot)) =
                    self.runtime_source(block, source, scope, capture)?
                {
                    prepaid = slot;
                    cost
                } else {
                    self.source(source, block.r#where.as_ref(), scope, capture, None)?
                }
            }
            None => {
                let mut cost = PlanCost {
                    rows: 1.0,
                    execution: CPU_TUPLE,
                    ..PlanCost::default()
                };
                self.result_filter(&mut cost, block.r#where.as_ref())?;
                cost
            }
        };
        if let Some(slot) = prepaid {
            self.subqueries(&mut cost, &block.subqueries[..slot], scope, capture)?;
            self.subqueries(&mut cost, &block.subqueries[slot + 1..], scope, capture)?;
        } else {
            self.subqueries(&mut cost, &block.subqueries, scope, capture)?;
        }
        let reduction = scan.filter(|_| block.reduces_scan());
        match block.compute {
            ComputePlan::Aggregate if reduction.is_none() => {
                cost.execution += self.unary(OperatorKind::HashAggregate, cost.rows);
                cost.startup = cost.execution;
                cost.rows = if block.group_by.is_empty() && block.grouping_sets.is_empty() {
                    1.0
                } else {
                    cost.rows.min(DEFAULT_NUM_DISTINCT) * block.grouping_sets.len().max(1) as f64
                };
                self.filter(&mut cost, block.having.as_ref(), &RelationStats::default())?;
            }
            ComputePlan::Window => {
                cost.execution += self.unary(OperatorKind::Window, cost.rows);
                cost.startup = cost.execution;
            }
            ComputePlan::Project | ComputePlan::Aggregate => {}
        }
        let units = self.target_units(block, scan.and_then(|path| path.layout.as_ref()))?;
        let mut input = None;
        if let Some(path) = reduction {
            input = Some(cost);
            self.reduce_scan(block, path, units, &mut cost)?;
        } else {
            cost.execution += CPU_OPERATOR * units * cost.rows;
        }
        if reduction.is_none() && (block.distinct || !block.distinct_on.is_empty()) {
            cost.execution += self.unary(OperatorKind::HashAggregate, cost.rows);
            cost.startup = cost.execution;
        }
        if let Some((path, output)) = scan.zip(capture) {
            let groups = self.prefix_groups(block, path, cost.rows)?;
            output.scan.set(Some(limited_scan::stages(
                block, path, input, groups, &mut cost,
            )));
            self.finish(
                &mut cost,
                false,
                block.limit.as_ref(),
                block.offset.as_ref(),
            );
            return Ok(cost);
        }
        self.finish(
            &mut cost,
            !block.order_by.is_empty()
                && !block
                    .from
                    .as_ref()
                    .and_then(|source| crate::optimizer::models::source_access(source))
                    .is_some_and(|(_, access)| {
                        access.ordered_prefix as usize == block.order_by.len()
                    }),
            block.limit.as_ref(),
            block.offset.as_ref(),
        );
        Ok(cost)
    }

    fn table(&self, table: &str, predicate: Option<&ScalarExpr>) -> Result<PlanCost, SQLError> {
        self.table_path(table, predicate, true, None)
    }

    fn scan_statistics(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        capture: Option<&Capture<'_, '_>>,
    ) -> Result<RelationStats, SQLError> {
        self.control.check()?;
        let stats = scan_statistics(self.statistics, table, predicate)
            .unwrap_or_else(|| RelationStats::new(DEFAULT_ROWS as u64));
        if let Some(capture) = capture {
            let layout = self
                .scan
                .and_then(|(scan, output)| scan.layout.as_ref().map(|layout| (layout, output)));
            capture.table_widths(self.statistics, layout)?;
        }
        Ok(stats)
    }

    fn source<'p>(
        &self,
        source: &'p SourcePlan,
        predicate: Option<&ScalarExpr>,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
        filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
    ) -> Result<PlanCost, SQLError> {
        Capture::node(capture, PlanCostInput::Source(source), || {
            self.source_cost(source, predicate, scope, capture, filters)
        })
    }

    fn join_selectivity(&self, on: Option<&ScalarExpr>, using: bool) -> Result<f64, SQLError> {
        Ok(if let Some(predicate) = on {
            self.cardinality
                .scalar_selectivity_with_control(
                    predicate,
                    &RelationStats::default(),
                    &self.control,
                )?
                .raw()
        } else if using {
            self.cardinality.default_selectivity
        } else {
            1.0
        })
    }

    fn source_cost<'p>(
        &self,
        source: &'p SourcePlan,
        predicate: Option<&ScalarExpr>,
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
        filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
    ) -> Result<PlanCost, SQLError> {
        self.control.check()?;
        let mut cost = match source {
            SourcePlan::Table {
                name,
                executable_query,
                ..
            } => {
                let cte = scope.and_then(|scope| scope.resolve(name));
                if let Some(query) = executable_query {
                    // Retained folded CTEs use their definition namespace; stored views have an independent namespace.
                    self.query(query, cte.and_then(Definition::namespace), capture)?
                } else if let Some(cte) = cte {
                    let producer = self.producer(cte, capture)?;
                    PlanCost {
                        rows: producer.rows,
                        execution: self.unary(OperatorKind::Project, producer.rows),
                        ..PlanCost::default()
                    }
                } else {
                    return self.join_input(source, name, filters, predicate, capture);
                }
            }
            SourcePlan::Values { rows, .. } => self.values(rows),
            SourcePlan::RetainedRows(source) => PlanCost {
                rows: source.rows() as f64,
                execution: self.unary(OperatorKind::TableScan, source.rows() as f64),
                relations: 0,
                startup: 0.0,
            },
            SourcePlan::Subquery { body, .. } => self.query(body, scope, capture)?,
            SourcePlan::Join {
                left,
                right,
                kind,
                on,
                using,
                natural,
                strategy,
                lateral,
                ..
            } => {
                let strategy = Capture::join_strategy(capture, *strategy)?;
                let left = self.source(left, None, scope, capture, filters)?;
                if let JoinExecutionStrategy::IndexNestedLoop { inner_column } = strategy {
                    let mut indexed =
                        self.index_join(left, source, inner_column, filters, capture)?;
                    self.filter(&mut indexed, predicate, &RelationStats::default())?;
                    return Ok(indexed);
                }
                if matches!(strategy, JoinExecutionStrategy::Merge { .. }) {
                    if let Some((ordered, mut joined)) =
                        crate::optimizer::priced_merge(source, left, self.statistics)?
                    {
                        Capture::node(capture, PlanCostInput::Source(right), || Ok(ordered))?;
                        self.filter(&mut joined, predicate, &RelationStats::default())?;
                        return Ok(joined);
                    }
                }
                let access = crate::optimizer::models::source_access(right);
                let right = self.source(right, None, scope, capture, filters)?;
                if let Some(mut joined) = crate::optimizer::priced_heap_join(
                    source,
                    strategy,
                    [left, right],
                    self.statistics,
                    &self.control,
                )? {
                    self.filter(&mut joined, predicate, &RelationStats::default())?;
                    return Ok(joined);
                }
                let operator =
                    join_operator(*kind, strategy, on.as_ref(), using.is_some() || *natural);
                let selectivity =
                    self.join_selectivity(on.as_ref(), using.is_some() || *natural)?;
                let rescan = lateral.then(|| {
                    access.map_or(right.execution, |(_, choice)| choice.costs.rescan.get())
                });
                self.join_cost(*kind, operator, rescan, left, right, selectivity)
            }
            SourcePlan::Function { .. } => self.function_source(source),
            SourcePlan::FunctionGroup { functions, .. } => PlanCost {
                rows: DEFAULT_ROWS,
                execution: functions.len() as f64 * self.unary(OperatorKind::Project, DEFAULT_ROWS),
                relations: functions.len(),
                startup: 0.0,
            },
        };
        if source.result_input().is_some() {
            self.result_filter(&mut cost, predicate)?;
        } else {
            self.filter(&mut cost, predicate, &RelationStats::default())?;
        }
        self.control.check()?;
        Ok(cost)
    }

    /// Cost a Result qualification once. Estimate against its single input
    /// under the same budget as table filters. A possible row is indivisible.
    fn result_filter(
        &self,
        cost: &mut PlanCost,
        predicate: Option<&ScalarExpr>,
    ) -> Result<(), SQLError> {
        if let Some(condition) = predicate {
            let units = uqa_sql::routines::inlining::evaluation_cost_with_control(
                condition,
                self.statistics.cost_routines(),
                &self.control,
            )?;
            cost.execution += CPU_OPERATOR * units;
            self.apply_selectivity(cost, condition, &RelationStats::new(1))?;
            cost.rows = cost.rows.ceil();
        }
        Ok(())
    }

    fn function_source(&self, source: &SourcePlan) -> PlanCost {
        if let Some((_, access)) = crate::optimizer::models::source_access(source) {
            return model_cost(access);
        }
        self.statistics.source_access_estimate(source).map_or_else(
            || PlanCost {
                rows: DEFAULT_ROWS,
                execution: self.unary(OperatorKind::Project, DEFAULT_ROWS),
                relations: 1,
                startup: 0.0,
            },
            |access| PlanCost {
                rows: access.output_rows,
                execution: access.cost,
                startup: access.cost,
                relations: 1,
            },
        )
    }

    fn join_cost(
        &self,
        kind: JoinKind,
        operator: OperatorKind,
        rescan: Option<f64>,
        mut left: PlanCost,
        right: PlanCost,
        selectivity: f64,
    ) -> PlanCost {
        left.startup = if matches!(
            operator,
            OperatorKind::HashJoinInner | OperatorKind::HashJoinOuter
        ) {
            let (build, probe) =
                if matches!(operator, OperatorKind::HashJoinInner) && left.rows < right.rows {
                    (left, right)
                } else {
                    (right, left)
                };
            build.execution
                + probe.startup
                + self.costs.estimate_hash_build(operator, build.rows).total()
        } else {
            left.startup + right.startup
        };
        left.execution += self
            .costs
            .estimate_join(operator, left.rows, right.rows)
            .total();
        if let Some(rescan) = rescan {
            left.execution += rescan * (left.rows - 1.0).max(0.0);
        }
        left.add_child(right);
        let rows = left.rows * right.rows * selectivity;
        left.rows = match kind {
            JoinKind::Left => rows.max(left.rows),
            JoinKind::Right => rows.max(right.rows),
            JoinKind::Full => rows.max(left.rows).max(right.rows),
            JoinKind::Inner | JoinKind::Cross => rows,
        };
        left
    }

    fn values(&self, rows: &[Vec<ScalarExpr>]) -> PlanCost {
        PlanCost {
            rows: rows.len() as f64,
            execution: self.unary(
                OperatorKind::Project,
                rows.iter().map(Vec::len).sum::<usize>() as f64,
            ),
            relations: 0,
            startup: 0.0,
        }
    }

    fn filter(
        &self,
        cost: &mut PlanCost,
        predicate: Option<&ScalarExpr>,
        stats: &RelationStats,
    ) -> Result<(), SQLError> {
        if let Some(predicate) = predicate {
            cost.execution += self.unary(OperatorKind::Filter, cost.rows);
            self.apply_selectivity(cost, predicate, stats)?;
        }
        Ok(())
    }

    fn apply_selectivity(
        &self,
        cost: &mut PlanCost,
        predicate: &ScalarExpr,
        stats: &RelationStats,
    ) -> Result<(), SQLError> {
        cost.rows *= self
            .cardinality
            .scalar_selectivity_with_control(predicate, stats, &self.control)?
            .raw();
        Ok(())
    }

    fn subqueries<'p>(
        &self,
        cost: &mut PlanCost,
        queries: &'p [QueryPlan],
        scope: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<(), SQLError> {
        for query in queries {
            let mut child = self.query(query, scope, capture)?;
            cost.startup += child.execution;
            child.execution *= cost.rows.max(1.0);
            cost.add_child(child);
        }
        Ok(())
    }

    fn finish(
        &self,
        cost: &mut PlanCost,
        sort: bool,
        limit: Option<&ScalarExpr>,
        offset: Option<&ScalarExpr>,
    ) {
        if sort {
            cost.execution += self.unary(OperatorKind::Sort, cost.rows);
            cost.startup = cost.execution;
        }
        let input_rows = cost.rows;
        let run = (cost.execution - cost.startup).max(0.0);
        if let Some(offset) = offset.and_then(literal_count) {
            let skipped = cost.rows.min(offset);
            if input_rows > 0.0 {
                cost.startup += run * skipped / input_rows;
            }
            cost.rows -= skipped;
        }
        if let Some(limit) = limit.and_then(literal_count) {
            cost.rows = cost.rows.min(limit);
            if input_rows > 0.0 {
                cost.execution = cost.startup + run * cost.rows / input_rows;
            }
        }
    }

    fn command<'p>(
        &self,
        command: &'p CommandPlan,
        outer: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        Capture::node(capture, PlanCostInput::Command(command), || {
            self.command_cost(command, outer, capture)
        })
    }

    fn command_cost<'p>(
        &self,
        command: &'p CommandPlan,
        outer: Scope<'p, '_>,
        capture: Option<&Capture<'p, '_>>,
    ) -> Result<PlanCost, SQLError> {
        self.control.check()?;
        let order =
            uqa_sql::semantics::reachable_command_cte_order_with_control(command, self.control)?;
        let definitions = Definitions::new(
            command.ctes(),
            outer,
            Capture::parent(capture),
            self.control,
        )?;
        let scope = definitions.namespace();
        let mut cost = match command {
            CommandPlan::Insert(plan) => plan.source.as_ref().map_or_else(
                || Ok(self.values(&plan.rows)),
                |query| self.query(query, scope, capture),
            )?,
            CommandPlan::Update(plan) => self.table(&plan.table, plan.predicate.as_ref())?,
            CommandPlan::Delete(plan) => self.table(&plan.table, plan.predicate.as_ref())?,
            CommandPlan::Merge(plan) => self.table(&plan.target, plan.target_predicate.as_ref())?,
            CommandPlan::Explain { body, .. } => match body.as_ref() {
                UnifiedPlan::Query(query) => self.query(query, scope, capture)?,
                UnifiedPlan::Command(command) => self.command(command, scope, capture)?,
            },
            _ => PlanCost::default(),
        };
        if let Some(source) = command.source_input() {
            let source = self.source(source, None, scope, capture, None)?;
            cost.startup += source.startup;
            cost.execution += self
                .costs
                .estimate_join(OperatorKind::NestedLoopJoin, cost.rows, source.rows)
                .total();
            cost.add_child(source);
        }
        self.subqueries(&mut cost, command.scalar_subqueries(), scope, capture)?;
        if command.mutation_target().is_some() {
            cost.execution += self.unary(OperatorKind::TableScan, cost.rows);
        }
        self.finish_definitions(&definitions, &order, &mut cost, capture)?;
        Ok(cost)
    }
}

fn literal_count(expression: &ScalarExpr) -> Option<f64> {
    match expression {
        ScalarExpr::Literal(Value::Int(value))
        | ScalarExpr::TypedLiteral {
            value: Value::Int(value),
            ..
        } if *value >= 0 => Some(*value as f64),
        _ => None,
    }
}

fn model_cost(access: &SelectedModelAccess) -> PlanCost {
    PlanCost {
        rows: access.work.rows as f64,
        execution: access.costs.total.get(),
        startup: access.costs.startup.get(),
        relations: 1,
    }
}

fn join_operator(
    kind: JoinKind,
    strategy: JoinExecutionStrategy,
    on: Option<&ScalarExpr>,
    keys: bool,
) -> OperatorKind {
    if kind == JoinKind::Cross {
        OperatorKind::CrossJoin
    } else if matches!(strategy, JoinExecutionStrategy::Merge { .. }) {
        OperatorKind::SortMergeJoin
    } else if matches!(strategy, JoinExecutionStrategy::NestedLoop { .. }) {
        OperatorKind::NestedLoopJoin
    } else if keys || on.is_some_and(has_equality) || strategy.hash_build_left().is_some() {
        if kind == JoinKind::Inner {
            OperatorKind::HashJoinInner
        } else {
            OperatorKind::HashJoinOuter
        }
    } else {
        OperatorKind::NestedLoopJoin
    }
}

fn has_equality(expression: &ScalarExpr) -> bool {
    match expression {
        ScalarExpr::Binary {
            op: BinaryOp::Equal,
            ..
        } => true,
        ScalarExpr::And(items) => items.iter().any(has_equality),
        _ => false,
    }
}
