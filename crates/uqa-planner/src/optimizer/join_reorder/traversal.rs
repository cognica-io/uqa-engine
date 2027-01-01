//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Visit statements in lexical order and rebuild eligible sources under their existing owner.

use super::{
    collect_conjuncts,
    materialization::{EmbeddedPredicates, PredicateOutput, PreparedJoin},
    output::{CallerPredicates, Output},
    CommandPlan, OptimizerResult, RelationalPlan, SourcePlan, SourceStatistics,
};
use crate::optimizer::OptimizerError;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::{
    plan::{
        CommandQuerySlot, MutableCommandPlan, MutableExecutablePlan, MutableQueryPlan,
        MutableSourcePlan, OwnedExecutablePlan, SourceChildSlot,
    },
    SQLError, ScalarExpr,
};

pub(in crate::optimizer) fn reorder_caller_plan(
    plan: MutableExecutablePlan,
    statistics: &dyn SourceStatistics,
    work: &ProductionControl<'_>,
    reorder_joins: bool,
) -> OptimizerResult<OwnedExecutablePlan> {
    let storage = ProductionControl::uncontrolled();
    let mut output = Output::new(work);
    let plan = reorder(
        plan,
        statistics,
        work,
        &storage,
        &mut CallerPredicates::new(&mut output),
        reorder_joins,
    )?;
    let (plan, _) = plan.finish(&storage)?.into_parts();
    Ok(OwnedExecutablePlan::from_parts(plan, output.finish()))
}

pub(in crate::optimizer) fn reorder_owned_plan(
    plan: MutableExecutablePlan,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
    reorder_joins: bool,
) -> OptimizerResult<MutableExecutablePlan> {
    reorder(
        plan,
        statistics,
        control,
        control,
        &mut EmbeddedPredicates,
        reorder_joins,
    )
    .map_err(|error| OptimizerError::Expression(error.into_sql()))
}

pub(super) fn reorder(
    plan: MutableExecutablePlan,
    statistics: &dyn SourceStatistics,
    work: &ProductionControl<'_>,
    storage: &ProductionControl<'_>,
    output: &mut impl PredicateOutput,
    reorder_joins: bool,
) -> OptimizerResult<MutableExecutablePlan> {
    Context {
        statistics,
        work,
        storage,
        output,
        reorder_joins,
    }
    .plan(plan)
}

pub(super) fn where_predicates<'q, 'work>(
    source: &SourcePlan,
    predicate: Option<&'q ScalarExpr>,
    work: ProductionControl<'work>,
) -> Result<ProductionVec<'work, &'q ScalarExpr>, SQLError> {
    let mut predicates = ProductionVec::new(work);
    if matches!(source, SourcePlan::Join { .. }) {
        if let Some(predicate) = predicate {
            collect_conjuncts(predicate, &mut predicates, &work)?;
        }
    }
    Ok(predicates)
}

struct Context<'a, 'c, P> {
    statistics: &'a dyn SourceStatistics,
    work: &'a ProductionControl<'c>,
    storage: &'a ProductionControl<'c>,
    output: &'a mut P,
    reorder_joins: bool,
}
impl<P: PredicateOutput> Context<'_, '_, P> {
    fn plan(&mut self, plan: MutableExecutablePlan) -> OptimizerResult<MutableExecutablePlan> {
        self.work.check().map_err(SQLError::from)?;
        Ok(match plan {
            MutableExecutablePlan::Query(query) => MutableExecutablePlan::Query(self.query(query)?),
            MutableExecutablePlan::Command(command) => {
                MutableExecutablePlan::Command(self.command(command)?)
            }
        })
    }
    fn query(&mut self, query: MutableQueryPlan) -> OptimizerResult<MutableQueryPlan> {
        let local = super::scope::JoinStatistics::new(self.statistics, &query.ctes, self.work)?;
        Context {
            statistics: local.selected(),
            work: self.work,
            storage: self.storage,
            output: self.output,
            reorder_joins: self.reorder_joins,
        }
        .query_in_scope(query)
    }
    fn query_in_scope(&mut self, query: MutableQueryPlan) -> OptimizerResult<MutableQueryPlan> {
        query.try_map_query_inputs(
            self.storage,
            self.work,
            |mut query, slot| {
                let inputs = if slot.is_some() && !query.ctes.is_empty() {
                    // A declaration introduces a new set of shadowed statistics.
                    query = self.query(query)?;
                    None
                } else {
                    for index in 0..query.ctes.len() {
                        query = query.try_map_cte(index, self.storage, |body| self.plan(body))?;
                    }
                    query = self.choose_query_source(query)?;
                    Some(query.root_inputs())
                };
                Ok((query, inputs.into_iter().flatten()))
            },
            Ok,
        )
    }

    fn choose_query_source(
        &mut self,
        mut query: MutableQueryPlan,
    ) -> OptimizerResult<MutableQueryPlan> {
        query = crate::optimizer::derived_pullup::bind_table_attributes(
            query,
            self.statistics,
            self.work,
        )?;
        query = crate::optimizer::derived_pullup::simplify_null_tests(
            query,
            self.statistics,
            self.work,
            self.storage,
        )?;
        let RelationalPlan::QueryBlock(block) = &query.root else {
            return Ok(query);
        };
        if self.reorder_joins && !block.subqueries.is_empty() {
            query = crate::optimizer::derived_pullup::membership::lift(
                query,
                self.statistics,
                self.work,
                self.storage,
            )?;
        }
        let RelationalPlan::QueryBlock(block) = &query.root else {
            unreachable!()
        };
        if let Some(path) = crate::plan_cost::choose_scan(block, self.statistics, self.work)? {
            query = query.set_access(path, self.storage)?;
        }
        let (parent, source) = query.take_source(self.storage)?;
        let Some(source) = source else {
            return Ok(parent);
        };
        let RelationalPlan::QueryBlock(block) = &parent.root else {
            unreachable!()
        };
        let predicates = where_predicates(&source, block.r#where.as_ref(), *self.work)?;
        let source = self.source(source, &predicates, Some(block))?;
        drop(predicates);
        Ok(parent.replace_source(Some(source), self.storage)?)
    }

    fn command(&mut self, command: MutableCommandPlan) -> OptimizerResult<MutableCommandPlan> {
        let local = super::scope::JoinStatistics::new(self.statistics, command.ctes(), self.work)?;
        Context {
            statistics: local.selected(),
            work: self.work,
            storage: self.storage,
            output: self.output,
            reorder_joins: self.reorder_joins,
        }
        .command_in_scope(command)
    }
    fn command_in_scope(
        &mut self,
        mut command: MutableCommandPlan,
    ) -> OptimizerResult<MutableCommandPlan> {
        self.work.check().map_err(SQLError::from)?;
        match &*command {
            CommandPlan::DeclareCursor { .. } => {
                return command.try_map_query_child_with_parent(
                    CommandQuerySlot::Body,
                    self.storage,
                    |_, query| self.query(query),
                )
            }
            CommandPlan::Call { args, .. } => {
                let count = args.len();
                for argument in 0..count {
                    let CommandPlan::Call { args, .. } = &*command else {
                        unreachable!()
                    };
                    for query in 0..args[argument].subqueries.len() {
                        command = command.try_map_query_child_with_parent(
                            CommandQuerySlot::CallArgumentSubquery { argument, query },
                            self.storage,
                            |_, query| self.query(query),
                        )?;
                    }
                }
                return Ok(command);
            }
            CommandPlan::Insert(_)
            | CommandPlan::Update(_)
            | CommandPlan::Delete(_)
            | CommandPlan::Merge(_) => {}
            _ => return Ok(command),
        }
        for index in 0..command.ctes().len() {
            command = command.try_map_cte(index, self.storage, |body| self.plan(body))?;
        }
        let subqueries = match &*command {
            CommandPlan::Insert(plan) => {
                let count = plan.subqueries.len();
                if plan.source.is_some() {
                    command = command.try_map_query_child_with_parent(
                        CommandQuerySlot::InsertSource,
                        self.storage,
                        |_, query| self.query(query),
                    )?;
                }
                count
            }
            CommandPlan::Update(plan) => plan.subqueries.len(),
            CommandPlan::Delete(plan) => plan.subqueries.len(),
            CommandPlan::Merge(plan) => plan.subqueries.len(),
            _ => unreachable!("selected mutation command"),
        };
        if !matches!(&*command, CommandPlan::Insert(_)) {
            command = command.try_map_source_with_parent(self.storage, |_, source| {
                self.source(source, &[], None)
            })?;
        }
        for index in 0..subqueries {
            command = command.try_map_query_child_with_parent(
                CommandQuerySlot::Subquery(index),
                self.storage,
                |_, query| self.query(query),
            )?;
        }
        Ok(command)
    }
    fn source(
        &mut self,
        source: MutableSourcePlan,
        external: &[&ScalarExpr],
        block: Option<&uqa_sql::plan::QueryBlockPlan>,
    ) -> OptimizerResult<MutableSourcePlan> {
        // Open schemas and ambiguous fields can only be projected from their
        // original slots. This constraint applies to every join in the range.
        let reorder = self.reorder_joins
            && block.is_none_or(|block| {
                !block
                    .projections
                    .iter()
                    .any(|item| matches!(item.expr, ScalarExpr::Star | ScalarExpr::Position(_)))
            });
        source.try_map_postorder(
            self.storage,
            self.work,
            |_, slot| {
                if slot.is_none() {
                    (external, block)
                } else {
                    (&[][..], None)
                }
            },
            |source, (predicates, block)| self.select_source(source, predicates, block, reorder),
        )
    }

    fn select_source(
        &mut self,
        mut source: MutableSourcePlan,
        external: &[&ScalarExpr],
        block: Option<&uqa_sql::plan::QueryBlockPlan>,
        reorder: bool,
    ) -> OptimizerResult<MutableSourcePlan> {
        match &*source {
            SourcePlan::Join { .. } => {
                if let Some((target, choice)) =
                    crate::plan_cost::PlanCostEstimator::new(self.statistics)
                        .lateral_model_access(&source, self.work)?
                {
                    source =
                        source.map_child(SourceChildSlot::Right, self.storage, |mut right| {
                            right.select_model_access(None, target, choice, self.storage)?;
                            Ok(right)
                        })?;
                }
            }
            SourcePlan::Subquery { .. } => {
                source = source.try_map_query(self.storage, |query| self.query(query))?;
            }
            SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => {
                crate::optimizer::models::select(
                    &mut source,
                    block,
                    self.statistics,
                    self.work,
                    self.storage,
                )?;
            }
            SourcePlan::Table { .. } | SourcePlan::Values { .. } | SourcePlan::RetainedRows(_) => {}
        }
        if !reorder || !matches!(&*source, SourcePlan::Join { .. }) {
            return Ok(source);
        }
        if let Some(choice) =
            super::selection::preserved_lookup(&source, external, self.statistics, self.work)?
        {
            return Ok(source.set_join_strategy(choice, self.storage)?);
        }
        let Some(prepared) =
            PreparedJoin::select(&source, external, self.statistics, self.work, self.output)?
        else {
            return Ok(source);
        };
        Ok(prepared.assemble(source, self.output, self.storage)?)
    }
}
