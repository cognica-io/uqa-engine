//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native optimizer traversal keeps mutable constructor owners through every ordered pass.

use super::{AggregateClassifier, ComputePlan, OptimizerConfig, RelationalPlan, SourcePlan};
use uqa_sql::{
    plan::{
        MutableCommandPlan, MutableExecutablePlan, MutableQueryPlan, MutableSourcePlan,
        OwnedScalarExpr, QueryChildSlot, QueryScalarSlot,
    },
    SQLError,
};

mod block;
mod commands;
mod demand;
mod sources;

pub(super) fn optimize_caller(
    plan: MutableExecutablePlan,
    config: &OptimizerConfig<'_>,
    aggregates: &dyn AggregateClassifier,
) -> Result<MutableExecutablePlan, SQLError> {
    Context::caller(config, aggregates).optimize(plan)
}

pub(super) fn optimize(
    plan: MutableExecutablePlan,
    config: &OptimizerConfig<'_>,
    aggregates: &dyn AggregateClassifier,
) -> Result<MutableExecutablePlan, SQLError> {
    Context::admitted(config, aggregates).optimize(plan)
}

pub(in crate::optimizer) struct Context<'a, 'scope> {
    pub config: &'a OptimizerConfig<'scope>,
    pub aggregates: &'a dyn AggregateClassifier,
    input: PlanInput,
}

#[derive(Clone, Copy)]
enum PlanInput {
    Caller,
    Admitted,
}

impl<'a, 'scope> Context<'a, 'scope> {
    pub(super) fn admitted(
        config: &'a OptimizerConfig<'scope>,
        aggregates: &'a dyn AggregateClassifier,
    ) -> Self {
        Self {
            config,
            aggregates,
            input: PlanInput::Admitted,
        }
    }

    pub(super) fn caller(
        config: &'a OptimizerConfig<'scope>,
        aggregates: &'a dyn AggregateClassifier,
    ) -> Self {
        Self {
            config,
            aggregates,
            input: PlanInput::Caller,
        }
    }

    fn optimize(&self, plan: MutableExecutablePlan) -> Result<MutableExecutablePlan, SQLError> {
        let storage = self.scalars().storage;
        let plan =
            plan.map_queries_with_workspace(&storage, &self.config.production, &mut |query| {
                Ok((self.initialize_compute(query)?, true))
            })?;
        let plan = super::source_demand::prune(plan, self.config, self.aggregates, storage)?;
        self.optimize_sources(plan)
    }

    fn scalars(&self) -> super::scalar::ScalarProduction<'a, 'scope> {
        match self.input {
            PlanInput::Caller => super::scalar::ScalarProduction::caller(self.config),
            PlanInput::Admitted => super::scalar::ScalarProduction::admitted(self.config),
        }
    }

    fn initialize_compute(&self, query: MutableQueryPlan) -> Result<MutableQueryPlan, SQLError> {
        self.config.production.check()?;
        if query.analyzed_output.is_none() {
            if let RelationalPlan::QueryBlock(block) = &query.root {
                let compute =
                    block.compute_kind_with_control(self.aggregates, &self.config.production)?;
                return query.set_compute(compute, &self.scalars().storage);
            }
        }
        Ok(query)
    }

    /// Bind the logical SELECT list before a cheaper physical join can exchange
    /// its operands. Qualified stars already refer to a particular range.
    fn bind_join_outputs(&self, query: MutableQueryPlan) -> Result<MutableQueryPlan, SQLError> {
        use super::derived_projection::ProjectionTarget;

        let RelationalPlan::QueryBlock(block) = &query.root else {
            return Ok(query);
        };
        if !self.config.enable_join_reordering
            || !matches!(block.from, Some(SourcePlan::Join { .. }))
            || !block
                .projections
                .iter()
                .any(|item| matches!(item.expr, uqa_sql::ScalarExpr::Star))
        {
            return Ok(query);
        }

        let output = query.analyzed_output.clone();
        let control = &self.config.production;
        match self.input {
            PlanInput::Admitted => query
                .expand(output.as_ref(), control)
                .map(|(query, _)| query),
            PlanInput::Caller => {
                let (mut query, _) = query.finish(&self.scalars().storage)?.into_parts();
                (&mut query).expand(output.as_ref(), control)?;
                Ok(MutableQueryPlan::uncontrolled(query))
            }
        }
    }

    // Source rewrites invalidate the analyzed layout before live CTEs and constants are planned.
    fn optimize_sources(
        &self,
        plan: MutableExecutablePlan,
    ) -> Result<MutableExecutablePlan, SQLError> {
        let storage = &self.scalars().storage;
        let plan = super::derived_pullup::rewrite(plan, self.config, storage)?;
        let plan =
            plan.map_queries_with_workspace(storage, &self.config.production, &mut |query| {
                let query =
                    query.prune_subqueries_with_workspace(storage, &self.config.production)?;
                let query = self.bind_join_outputs(query)?;
                // A positional projection still needs its analyzed range until
                // the scan can bind it against the selected physical owner.
                let query = if super::derived_pullup::has_range_projection(&query) {
                    query
                } else {
                    query.discard_source_analysis(storage)?
                };
                Ok((query, true))
            })?;
        self.plan(plan)
    }

    pub(super) fn plan(
        &self,
        plan: MutableExecutablePlan,
    ) -> Result<MutableExecutablePlan, SQLError> {
        Ok(match plan {
            MutableExecutablePlan::Query(query) => MutableExecutablePlan::Query(self.query(query)?),
            MutableExecutablePlan::Command(command) => {
                MutableExecutablePlan::Command(self.command(command)?)
            }
        })
    }

    pub(in crate::optimizer) fn scalar(
        &self,
        expression: OwnedScalarExpr,
    ) -> Result<OwnedScalarExpr, SQLError> {
        super::scalar::owned::optimize_in(expression, self.scalars())
    }

    fn qualification(&self, expression: OwnedScalarExpr) -> Result<OwnedScalarExpr, SQLError> {
        super::scalar::qualification::qualification(expression, self.scalars())
    }

    fn access_predicate(&self, expression: OwnedScalarExpr) -> Result<OwnedScalarExpr, SQLError> {
        if self.config.enable_filter_pushdown {
            super::access_path::owned::prioritize(
                expression,
                &self.scalars().storage,
                &self.config.production,
            )
        } else {
            Ok(expression)
        }
    }

    fn planned_ctes(
        &self,
        statement: uqa_sql::plan::PlanRef<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<bool>>, SQLError> {
        uqa_sql::semantics::planned_cte_declarations_with_control(
            statement,
            self.config
                .routine_inlining
                .map(|catalog| catalog.volatility),
            self.config.production,
        )
    }

    pub(in crate::optimizer) fn query(
        &self,
        query: MutableQueryPlan,
    ) -> Result<MutableQueryPlan, SQLError> {
        let control = &self.config.production;
        query.try_map_query_inputs(
            &self.scalars().storage,
            control,
            |query, _| {
                let query = self.prepare_query(query)?;
                let count = query.scalar_subqueries().len();
                let live = super::subqueries::live_slots_for_query(&query, *control)?;
                let slots = live.into_iter().filter_map(move |(index, ())| {
                    (index < count).then_some(QueryChildSlot::Subquery(index))
                });
                Ok((query, slots))
            },
            |query| self.complete_query(query),
        )
    }

    fn prepare_query(&self, mut query: MutableQueryPlan) -> Result<MutableQueryPlan, SQLError> {
        let control = &self.config.production;
        let storage = &self.scalars().storage;
        control.check()?;
        query = query
            .apply_grouping(storage)?
            .prune_subqueries_with_workspace(storage, control)?;
        query = self.prune_cte_outputs(query)?;
        let planned = self.planned_ctes(uqa_sql::plan::PlanRef::Query(&query))?;
        for (index, &selected) in planned.iter().enumerate() {
            control.check()?;
            if selected {
                query = query.map_cte(index, storage, |body| self.plan(body))?;
            }
        }
        drop(planned);
        match &query.root {
            RelationalPlan::QueryBlock(_) => return self.block(query),
            RelationalPlan::SetOp { .. } => {
                query = query
                    .map_query_child(QueryChildSlot::Left, storage, |query| self.query(query))?;
                query = query
                    .map_query_child(QueryChildSlot::Right, storage, |query| self.query(query))?;
            }
            RelationalPlan::Values { .. } => {}
        }
        self.scalars().query_inputs(query)
    }
}
