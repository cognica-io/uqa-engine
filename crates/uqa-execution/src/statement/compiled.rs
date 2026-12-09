//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute compiled statements with planning and statement scopes captured at their point of use.

use super::{context::StatementExecutionInputs, plan_executor::UnifiedPlanExecutor};
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::{
    binding::statements::AnalyzedResult,
    plan::{AggregateClassifier, CommandPlan, ExecutablePlanOptimizer, UnifiedPlan},
    SQLError, SQLParam, SQLResult, Statement,
};

pub struct CompiledStatementContext<'a, S: Clone + 'static> {
    pub aggregates: &'a dyn AggregateClassifier,
    pub planning: &'a dyn ExecutablePlanOptimizer,
    pub statements: &'a dyn StatementExecutionInputs<S>,
    /// The session's cancellation, which the statement's analysis, planning and execution observe.
    pub cancellation: &'a uqa_core::CancellationToken,
}

pub fn execute<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    statement: Statement,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let plan = UnifiedPlan::lower_borrowed_for_rewrite(&statement, context.aggregates, &control)?;
    let plan = context
        .planning
        .plan_owned_for_execution(plan, params, &control)?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .execute(&plan)
}

pub fn execute_plan<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    plan: UnifiedPlan,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let plan = context.planning.plan_owned_for_execution(
        plan.copy_for_rewrite(&control)?,
        params,
        &control,
    )?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .execute(&plan)
}

/// COPY has already selected its table and input columns. Enter their single mutation command
/// with the external row source so locks, row preparation, triggers and rollback span the stream.
pub fn execute_copy_insert<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    target: uqa_sql::ast::InsertStmt,
    rows: &mut crate::copy::CopyRows<'_>,
) -> Result<u64, SQLError> {
    let _thread = super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let plan = UnifiedPlan::lower_borrowed_for_rewrite(
        &Statement::Insert(target),
        context.aggregates,
        &resources.control(),
    )?;
    let uqa_sql::plan::MutableExecutablePlan::Command(command) = plan else {
        unreachable!("lowered INSERT command");
    };
    let CommandPlan::Insert(insert) = &*command else {
        unreachable!("lowered INSERT target");
    };
    let execution = context.statements.statement_execution_context();
    let mutations = execution.mutations.mutation_context();
    mutations
        .transactions
        .with_command(Box::new(|command| {
            crate::mutation::insert::table::run_table_insert_from(
                &command.statement,
                command.insert_planning(),
                insert,
                &[],
                None,
                Some(rows),
            )
        }))
        .map(|output| output.affected_rows)
}

/// A prepared owner has already analyzed and selected this executable. Capture
/// fresh execution inputs without binding or optimizing it a second time.
pub fn execute_selected_plan<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    plan: &UnifiedPlan,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .execute(plan)
}

/// Run a statement once `check` accepts what its analysis derives about its result.
pub fn execute_checked_plan<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    plan: UnifiedPlan,
    params: &[SQLParam],
    check: &dyn Fn(&AnalyzedResult) -> Result<(), SQLError>,
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let (plan, result) = context.planning.plan_owned_with_result(
        plan.copy_for_rewrite(&control)?,
        params,
        &control,
    )?;
    check(&result)?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .execute(&plan)
}

pub fn execute_with_privilege_subject<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    statement: Statement,
    params: &[SQLParam],
    privilege_subject: &RoleReference,
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let plan = stored_plan(context, statement, params)?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .with_privilege_subject(privilege_subject)
        .execute(&plan)
}

/// Finish a stored rule action under its owner, keeping query and mutation output in bounded physical storage.
pub fn execute_output_with_privilege_subject<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    action: uqa_sql::semantics::rules::binding::RuleAction,
    params: &[SQLParam],
    inherited_ctes: Option<&crate::query::CTEScope<S>>,
    privilege_subject: &RoleReference,
    consumer: Option<std::rc::Rc<dyn crate::query::consumer::QueryRowConsumer + '_>>,
) -> Result<super::plan_executor::StatementOutput, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let plan = action.lower_with_control(context.aggregates, &control)?;
    let plan = context
        .planning
        .plan_owned_for_execution(plan, params, &control)?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .with_privilege_subject(privilege_subject)
        .with_inherited_ctes(inherited_ctes)
        .execute_for_output_mode(
            &plan,
            consumer.map_or(
                crate::query::statement::consumer::QueryOutputMode::SharedSpill,
                crate::query::statement::consumer::QueryOutputMode::physical_consumer,
            ),
        )
}

fn stored_plan<S: Clone + 'static>(
    context: &CompiledStatementContext<'_, S>,
    statement: Statement,
    params: &[SQLParam],
) -> Result<uqa_sql::plan::SharedExecutablePlan, SQLError> {
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let plan = UnifiedPlan::lower_borrowed_for_rewrite(&statement, context.aggregates, &control)?
        .mark_catalog_relations_bound(&control)?;
    context
        .planning
        .plan_owned_for_execution(plan, params, &control)
}

pub fn execute_optimized_command<S: Clone + Send + Sync + 'static>(
    context: &CompiledStatementContext<'_, S>,
    command: &CommandPlan,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.cancellation);
    let resources = context.planning.planning_control()?;
    let control = resources.control();
    let plan = uqa_sql::plan::MutableExecutablePlan::Command(command.copy_for_rewrite(&control)?)
        .finish(&control)?;
    UnifiedPlanExecutor::new_nested(context.statements.statement_execution_context(), params)
        .execute(&plan)
}

#[cfg(test)]
mod tests;
