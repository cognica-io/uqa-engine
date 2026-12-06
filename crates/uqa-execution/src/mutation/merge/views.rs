//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! MERGE pairing and INSTEAD OF trigger execution for view targets.
use super::codec::MergePairKind;
use crate::mutation::output::MutationOutput;
use crate::mutation::statement::context::MutationStatementContext;
use crate::mutation::{
    assignment::MutationAssignmentContext,
    expressions::eval_mutation_expr,
    returning::ReturningExecutionContext,
    rows::join_rows as dml_join_rows,
    statement_end,
    triggers::context::TriggerContext,
    views::commands::{materialize_view_rows, resolve_view_target, target_row, TriggerViewChecks},
};
use crate::query::{scope::StatementCommands, sources::build_join_spill_with_ctes, CTEScope};
use crate::{OwnedPhysicalRow, RowSchema};
use uqa_core::Value;
use uqa_sql::{
    plan::{MergePlan, MergeWhenPlan},
    semantics::view_mutation::{target_columns, ViewMutationTarget},
    SQLError, SQLParam, ScalarExpr,
};
mod codec;
use codec::{
    decode_view_merge_pair, encode_view_merge_pair, view_merge_pair_schema, ViewMergePair,
};

struct PairingInput<'a, S: Clone + 'static> {
    context: &'a MutationStatementContext<'a, S>,
    target: &'a ViewMutationTarget,
    plan: &'a MergePlan,
    candidates: &'a crate::SharedSpill,
    source_rows: &'a crate::SharedSpill,
    params: &'a [SQLParam],
    ctes: &'a CTEScope<S>,
}

fn build_view_merge_pairings<S: Clone + 'static>(
    input: PairingInput<'_, S>,
) -> Result<crate::SharedSpill, SQLError> {
    let PairingInput {
        context,
        target,
        plan,
        candidates,
        source_rows,
        params,
        ctes,
    } = input;
    let runtime = context.query.source.relational.runtime;
    let work_mem = crate::query::projection::physical_work_mem_bytes(runtime)?.max(1);
    let mut pairings = super::pairing::MergeInputPairs::new(
        context,
        plan,
        params,
        ctes,
        source_rows,
        view_merge_pair_schema(source_rows.row_schema()),
        work_mem,
    )?;
    for candidate in candidates
        .read_rows()
        .map_err(crate::physical::physical_exec_error)?
    {
        runtime.check_cancelled()?;
        let values = candidate
            .map_err(crate::physical::physical_exec_error)?
            .row
            .into_physical_values();
        let target_row = target_row(target, &plan.target_qualifier, &values)?;
        pairings.pair_target(&target_row, |kind, source| {
            Ok(encode_view_merge_pair(kind, Some(&values), source))
        })?;
    }
    pairings
        .finish(|source| encode_view_merge_pair(MergePairKind::NotMatchedByTarget, None, source))
}

enum SelectedViewMergeAction {
    Nothing,
    Update {
        old: Vec<Value>,
        new: Vec<Value>,
        updated_columns: Vec<String>,
    },
    Delete {
        old: Vec<Value>,
    },
    Insert {
        new: Vec<Value>,
    },
}

fn clause_matches_kind(clause: &MergeWhenPlan, kind: MergePairKind) -> bool {
    match kind {
        MergePairKind::Matched => matches!(
            clause,
            MergeWhenPlan::UpdateMatched { .. }
                | MergeWhenPlan::DeleteMatched { .. }
                | MergeWhenPlan::NothingMatched { .. }
        ),
        MergePairKind::NotMatchedBySource => matches!(
            clause,
            MergeWhenPlan::UpdateNotMatchedBySource { .. }
                | MergeWhenPlan::DeleteNotMatchedBySource { .. }
                | MergeWhenPlan::NothingNotMatchedBySource { .. }
        ),
        MergePairKind::NotMatchedByTarget => matches!(
            clause,
            MergeWhenPlan::InsertNotMatched { .. } | MergeWhenPlan::NothingNotMatched { .. }
        ),
    }
}

struct ActionSelection<'a, S: Clone + 'static> {
    assignment: MutationAssignmentContext<'a, S>,
    target: &'a ViewMutationTarget,
    plan: &'a MergePlan,
    pair: &'a ViewMergePair,
    action_row: &'a OwnedPhysicalRow,
    params: &'a [SQLParam],
    ctes: &'a CTEScope<S>,
}

fn select_view_merge_action<S: Clone + 'static>(
    input: ActionSelection<'_, S>,
) -> Result<SelectedViewMergeAction, SQLError> {
    for clause in &input.plan.when_clauses {
        if !clause_matches_kind(clause, input.pair.kind) {
            continue;
        }
        let condition = match clause {
            MergeWhenPlan::UpdateMatched { condition, .. }
            | MergeWhenPlan::DeleteMatched { condition }
            | MergeWhenPlan::UpdateNotMatchedBySource { condition, .. }
            | MergeWhenPlan::DeleteNotMatchedBySource { condition }
            | MergeWhenPlan::InsertNotMatched { condition, .. }
            | MergeWhenPlan::NothingMatched { condition }
            | MergeWhenPlan::NothingNotMatched { condition }
            | MergeWhenPlan::NothingNotMatchedBySource { condition } => condition,
        };
        if let Some(condition) = condition {
            let value = eval_mutation_expr(
                input.assignment.expressions,
                input.ctes,
                condition,
                Some(input.action_row),
                input.params,
            )?;
            if !uqa_sql::expr::truthy(&value)? {
                continue;
            }
        }
        return selected_clause_action(&input, clause);
    }
    Ok(SelectedViewMergeAction::Nothing)
}

fn selected_clause_action<S: Clone + 'static>(
    input: &ActionSelection<'_, S>,
    clause: &MergeWhenPlan,
) -> Result<SelectedViewMergeAction, SQLError> {
    match clause {
        MergeWhenPlan::UpdateMatched { assignments, .. }
        | MergeWhenPlan::UpdateNotMatchedBySource { assignments, .. } => {
            let old = input
                .pair
                .target
                .clone()
                .ok_or_else(|| SQLError::Internal("view MERGE update lost OLD".into()))?;
            let mut new = old.clone();
            for (assignment_index, assignment) in assignments.iter().enumerate() {
                let source = crate::mutation::assignment::AssignmentSource::evaluate(
                    input.assignment,
                    input.ctes,
                    assignment,
                    Some(input.action_row),
                    input.params,
                )?;
                for (target_position, target) in assignment.target.targets().iter().enumerate() {
                    let position = input
                        .target
                        .columns
                        .iter()
                        .position(|column| column == &target.column)
                        .ok_or_else(|| SQLError::UnknownColumn(target.column.clone()))?;
                    new[position] = crate::mutation::assignment::eval_typed_assignment_input(
                        input.assignment,
                        input.ctes,
                        crate::mutation::assignment::TypedAssignmentTarget {
                            target,
                            ty: input.target.schema.column_type(position),
                            current: Some(&new[position]),
                            final_column_write: crate::mutation::assignment::final_column_write(
                                assignments,
                                assignment_index,
                                target_position,
                            ),
                        },
                        source.input(assignment.target.source_position(target_position)),
                        Some(input.action_row),
                        input.params,
                    )?;
                }
            }
            Ok(SelectedViewMergeAction::Update {
                old,
                new,
                updated_columns: assignments
                    .iter()
                    .flat_map(|assignment| assignment.target.column_names())
                    .map(str::to_owned)
                    .collect(),
            })
        }
        MergeWhenPlan::DeleteMatched { .. } | MergeWhenPlan::DeleteNotMatchedBySource { .. } => {
            Ok(SelectedViewMergeAction::Delete {
                old: input
                    .pair
                    .target
                    .clone()
                    .ok_or_else(|| SQLError::Internal("view MERGE delete lost OLD".into()))?,
            })
        }
        MergeWhenPlan::InsertNotMatched {
            columns, values, ..
        } => build_view_merge_insert(input, columns, values),
        MergeWhenPlan::NothingMatched { .. }
        | MergeWhenPlan::NothingNotMatched { .. }
        | MergeWhenPlan::NothingNotMatchedBySource { .. } => Ok(SelectedViewMergeAction::Nothing),
    }
}

fn build_view_merge_insert<S: Clone + 'static>(
    input: &ActionSelection<'_, S>,
    explicit_columns: &[uqa_sql::ast::AssignmentTarget<ScalarExpr>],
    expressions: &[ScalarExpr],
) -> Result<SelectedViewMergeAction, SQLError> {
    let columns = target_columns(input.target, explicit_columns, "INSERT")?;
    let mut new = vec![Value::Null; input.target.columns.len()];
    for (index, (column, expression)) in columns.iter().zip(expressions).enumerate() {
        let position = input
            .target
            .columns
            .iter()
            .position(|candidate| candidate == &column.column)
            .ok_or_else(|| SQLError::UnknownColumn(column.column.clone()))?;
        new[position] = evaluate_view_assignment(
            input.assignment,
            input.target,
            position,
            column,
            Some(&new[position]),
            !columns[index + 1..]
                .iter()
                .any(|next| next.column == column.column),
            expression,
            input.action_row,
            input.params,
            input.ctes,
        )?;
    }
    Ok(SelectedViewMergeAction::Insert { new })
}

#[expect(
    clippy::too_many_arguments,
    reason = "preserves original MERGE input and composed view target"
)]
fn evaluate_view_assignment<S: Clone + 'static>(
    assignment: MutationAssignmentContext<'_, S>,
    target: &ViewMutationTarget,
    position: usize,
    assignment_target: &uqa_sql::ast::AssignmentTarget<ScalarExpr>,
    current: Option<&Value>,
    final_column_write: bool,
    expression: &ScalarExpr,
    row: &OwnedPhysicalRow,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Value, SQLError> {
    crate::mutation::assignment::eval_typed_assignment(
        assignment,
        ctes,
        crate::mutation::assignment::TypedAssignmentTarget {
            target: assignment_target,
            ty: target.schema.column_type(position),
            current,
            final_column_write,
        },
        expression,
        Some(row),
        params,
    )
}

struct ViewMergeActionContext<'a, S: Clone + 'static> {
    assignment: MutationAssignmentContext<'a, S>,
    triggers: &'a TriggerContext<'a>,
    checks: TriggerViewChecks<'a, S>,
    returning: &'a ReturningExecutionContext<'a, S>,
    target: &'a ViewMutationTarget,
    plan: &'a MergePlan,
    source_schema: &'a RowSchema,
    source_relation: uqa_sql::ast::InternalRelationId,
    params: &'a [SQLParam],
    ctes: &'a CTEScope<S>,
}

struct ViewMergeActionResult {
    affected: bool,
    returning: Option<OwnedPhysicalRow>,
}

impl ViewMergeActionResult {
    fn suppressed() -> Self {
        Self {
            affected: false,
            returning: None,
        }
    }
}

fn execute_selected_action<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pair: &ViewMergePair,
    action: SelectedViewMergeAction,
) -> Result<ViewMergeActionResult, SQLError> {
    match action {
        SelectedViewMergeAction::Nothing => Ok(ViewMergeActionResult::suppressed()),
        SelectedViewMergeAction::Update {
            old,
            new,
            updated_columns,
        } => execute_view_merge_update(context, pair, &old, &new, &updated_columns),
        SelectedViewMergeAction::Delete { old } => execute_view_merge_delete(context, pair, &old),
        SelectedViewMergeAction::Insert { new } => execute_view_merge_insert(context, pair, &new),
    }
}

fn execute_view_merge_update<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pair: &ViewMergePair,
    old: &[Value],
    new: &[Value],
    updated_columns: &[String],
) -> Result<ViewMergeActionResult, SQLError> {
    let Some(final_new) = crate::mutation::triggers::fire_instead_of_row_triggers(
        context.triggers,
        &context.target.canonical_name,
        uqa_sql::ast::TriggerEvent::Update,
        Some(old),
        Some(new),
        updated_columns,
    )?
    else {
        return Ok(ViewMergeActionResult::suppressed());
    };
    context.checks.validate(&final_new)?;
    let returning = build_action_returning(
        context,
        pair,
        &final_new,
        Some(old),
        Some(&final_new),
        "UPDATE",
    )?;
    Ok(ViewMergeActionResult {
        affected: true,
        returning,
    })
}

fn execute_view_merge_delete<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pair: &ViewMergePair,
    old: &[Value],
) -> Result<ViewMergeActionResult, SQLError> {
    if crate::mutation::triggers::fire_instead_of_row_triggers(
        context.triggers,
        &context.target.canonical_name,
        uqa_sql::ast::TriggerEvent::Delete,
        Some(old),
        None,
        &[],
    )?
    .is_none()
    {
        return Ok(ViewMergeActionResult::suppressed());
    }
    let returning = build_action_returning(context, pair, old, Some(old), None, "DELETE")?;
    Ok(ViewMergeActionResult {
        affected: true,
        returning,
    })
}

fn execute_view_merge_insert<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pair: &ViewMergePair,
    new: &[Value],
) -> Result<ViewMergeActionResult, SQLError> {
    let Some(final_new) = crate::mutation::triggers::fire_instead_of_row_triggers(
        context.triggers,
        &context.target.canonical_name,
        uqa_sql::ast::TriggerEvent::Insert,
        None,
        Some(new),
        &[],
    )?
    else {
        return Ok(ViewMergeActionResult::suppressed());
    };
    context.checks.validate(&final_new)?;
    let returning =
        build_action_returning(context, pair, &final_new, None, Some(&final_new), "INSERT")?;
    Ok(ViewMergeActionResult {
        affected: true,
        returning,
    })
}

fn build_action_returning<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pair: &ViewMergePair,
    current: &[Value],
    old: Option<&[Value]>,
    new: Option<&[Value]>,
    action: &str,
) -> Result<Option<OwnedPhysicalRow>, SQLError> {
    if context.plan.returning.is_empty() {
        return Ok(None);
    }
    super::returning::build_view_merge_returning_row(
        context.returning,
        super::returning::ViewMergeReturningRow {
            table: &context.target.canonical_name,
            target_qualifier: &context.plan.target_qualifier,
            current,
            old,
            new,
            returning_aliases: &context.plan.returning_aliases,
            source_row: &pair.source,
            source_schema: context.source_schema,
            source_relation: context.source_relation,
            action,
        },
        &context.plan.returning,
        context.params,
        context.ctes,
    )
    .map(Some)
}

fn execute_view_merge_pairs<S: Clone + 'static>(
    context: &ViewMergeActionContext<'_, S>,
    pairings: &crate::SharedSpill,
) -> Result<(u64, crate::mutation::returning::ReturningRows), SQLError> {
    let null_target = target_row(
        context.target,
        &context.plan.target_qualifier,
        &vec![Value::Null; context.target.columns.len()],
    )?;
    let mut affected = 0_u64;
    let mut returning =
        crate::mutation::returning::ReturningRows::new(context.returning.relational.runtime)?;
    for pair in pairings
        .read_rows()
        .map_err(crate::physical::physical_exec_error)?
    {
        let pair = decode_view_merge_pair(pair.map_err(crate::physical::physical_exec_error)?)?;
        let target = pair
            .target
            .as_deref()
            .map(|values| target_row(context.target, &context.plan.target_qualifier, values))
            .transpose()?;
        let action_row = match pair.kind {
            MergePairKind::Matched => {
                dml_join_rows(target.as_ref().unwrap_or(&null_target), &pair.source)
            }
            MergePairKind::NotMatchedBySource => target.unwrap_or_else(|| null_target.clone()),
            MergePairKind::NotMatchedByTarget => pair.source.clone(),
        };
        let action = select_view_merge_action(ActionSelection {
            assignment: context.assignment,
            target: context.target,
            plan: context.plan,
            pair: &pair,
            action_row: &action_row,
            params: context.params,
            ctes: context.ctes,
        })?;
        let result = execute_selected_action(context, &pair, action)?;
        affected += u64::from(result.affected);
        if let Some(row) = result.returning {
            returning.push_to(row, context.returning.destination)?;
        }
    }
    Ok((affected, returning))
}

pub fn run_view_merge<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    plan: &MergePlan,
    params: &[SQLParam],
    inherited_ctes: Option<&CTEScope<S>>,
) -> Result<MutationOutput, SQLError> {
    let mutation = &context.mutation;
    let assignment = mutation.preparation.referential.assignment;
    let triggers = &mutation.preparation.referential.triggers;
    let returning = &mutation.preparation.returning;
    let PreparedViewMerge {
        target,
        events,
        statement_snapshot,
    } = prepare_view_merge(context, plan, params, inherited_ctes)?;
    super::analysis::reject_set_valued_inserts(context.query.source.ctes.routines, plan)?;
    let (statement_commands, _running_statement) = begin_view_merge_statement(
        context.query.source.ctes,
        inherited_ctes,
        triggers,
        &events,
        &target,
    )?;
    let mut statement_scope = None;
    let mut execute_read =
        |read_context: &MutationStatementContext<'_, S>| -> Result<MutationOutput, SQLError> {
            let ctes = statement_scope.insert(
                read_context
                    .mutation
                    .scopes
                    .command_scope(plan.statement_privilege_subject.as_ref(), false)?,
            );
            initialize_view_merge_scope(
                context,
                plan,
                params,
                ctes,
                inherited_ctes,
                &statement_commands,
                statement_snapshot.clone(),
            )?;
            let ViewMergeRows {
                source_rows,
                pairings,
                snapshot,
            } = pair_view_merge_rows(read_context, &target, plan, params, ctes)?;
            let source_relation = uqa_sql::ast::InternalRelationId::allocate();
            let resources = context.query.source.ctes.production_resources()?;
            let supplied_columns = uqa_sql::semantics::merge::merge_supplied_columns_with_control(
                plan,
                &target.columns,
                &resources.control(),
            )?;
            let action_context = ViewMergeActionContext {
                assignment,
                triggers,
                checks: TriggerViewChecks {
                    expressions: assignment.expressions,
                    constraints: mutation.preparation.referential.constraints,
                    target: &target,
                    target_qualifier: &plan.target_qualifier,
                    checks: &plan.view_checks,
                    supplied: &supplied_columns,
                    params,
                    scope: &snapshot,
                },
                returning,
                target: &target,
                plan,
                source_schema: source_rows.row_schema(),
                source_relation,
                params,
                ctes: &snapshot,
            };
            let (affected, returning_rows) = execute_view_merge_pairs(&action_context, &pairings)?;
            statement_end::end_command(
                &statement_commands,
                triggers,
                &events.after_statements(&target.canonical_name),
                crate::mutation::triggers::events::AfterRowEvents::default(),
            )?;
            super::returning::finish_view_merge_returning(
                returning,
                super::returning::ViewMergeReturningResult {
                    stmt: plan,
                    source_schema: source_rows.row_schema(),
                    source_relation,
                    params,
                    ctes,
                    rows: returning_rows,
                    affected,
                },
            )
        };
    let result = match statement_snapshot.as_deref() {
        Some(snapshot) => context.with_snapshot(snapshot, execute_read),
        None => execute_read(context),
    };
    statement_end::finish_statement(
        context,
        params,
        &plan.ctes,
        statement_scope.as_mut(),
        result,
    )
}

/// The rows a view MERGE acts on.
struct ViewMergeRows<S: Clone + 'static> {
    source_rows: crate::SharedSpill,
    /// Each source row with the view row it matches, or with none.
    pairings: crate::SharedSpill,
    /// The statement's snapshot, which the actions read under.
    snapshot: CTEScope<S>,
}

/// Read the MERGE's source and the view's rows under the statement's snapshot and pair them.
fn pair_view_merge_rows<S: Clone + Send + Sync + 'static>(
    read_context: &MutationStatementContext<'_, S>,
    target: &ViewMutationTarget,
    plan: &MergePlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
) -> Result<ViewMergeRows<S>, SQLError> {
    let retained = read_context.mutation.scopes.read_control()?;
    let control = uqa_core::memory::ProductionControl::new(
        retained.memory(),
        retained.cancellation(),
        read_context.mutation.scopes.cancellation(),
    );
    let source_privilege_expressions =
        uqa_sql::semantics::view_privileges::merge_privilege_expressions_with_control(
            plan, &control,
        )?;
    crate::query::privileges::ensure_select_privileges_for_source_expressions_with_control(
        &plan.source,
        &source_privilege_expressions,
        ctes,
        &control,
    )?;
    let source_rows =
        build_join_spill_with_ctes(&read_context.query.source, &plan.source, params, ctes)?;
    let mut target_scope = ctes.returning_statement_snapshot_scope_with_control(&control)?;
    let candidates = materialize_view_rows(&read_context.query, target, params, &mut target_scope)?;
    let snapshot = ctes.returning_statement_snapshot_scope_with_control(&control)?;
    let pairings = build_view_merge_pairings(PairingInput {
        context: read_context,
        target,
        plan,
        candidates: &candidates,
        source_rows: &source_rows,
        params,
        ctes: &snapshot,
    })?;
    Ok(ViewMergeRows {
        source_rows,
        pairings,
        snapshot,
    })
}

/// The statement a view MERGE belongs to, with the BEFORE STATEMENT triggers of the view fired for the MERGE's actions.
fn begin_view_merge_statement<S: Clone>(
    context: crate::query::cte::CTEExecutionContext<'_, S>,
    inherited_ctes: Option<&CTEScope<S>>,
    triggers: &TriggerContext<'_>,
    events: &super::statement_events::MergeStatementEvents,
    target: &ViewMutationTarget,
) -> Result<
    (
        std::sync::Arc<StatementCommands>,
        Option<statement_end::RunningStatement>,
    ),
    SQLError,
> {
    let (statement_commands, running_statement) =
        statement_end::statement_commands(context, inherited_ctes)?;
    statement_end::fire_before_statements(
        &statement_commands,
        triggers,
        &events.before_statements(&target.canonical_name),
    )?;
    Ok((statement_commands, running_statement))
}

/// Initialize the statement-owned scope; partial CTE construction remains owned by the caller's completion boundary.
fn initialize_view_merge_scope<S: Clone>(
    context: &MutationStatementContext<'_, S>,
    plan: &MergePlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
    inherited_ctes: Option<&CTEScope<S>>,
    statement_commands: &std::sync::Arc<StatementCommands>,
    statement_snapshot: Option<std::sync::Arc<S>>,
) -> Result<(), SQLError> {
    if let Some(parent) = inherited_ctes {
        ctes.inherit_cte_bindings_with_control(
            parent,
            &context.query.source.ctes.production_resources()?.control(),
        )?;
    }
    ctes.set_statement_commands(std::sync::Arc::clone(statement_commands));
    ctes.set_command_cte_snapshot(statement_snapshot);
    crate::query::cte::materialize_command_ctes(
        context.query.source.ctes,
        &plan.ctes,
        |control| {
            uqa_sql::semantics::primary_command_cte_references_with_control(
                &plan.ctes,
                plan.query_inputs(),
                plan.source_input(),
                control,
            )
        },
        params,
        ctes,
    )?;
    let arena_resources = context.query.source.ctes.production_resources()?;
    ctes.set_scalar_subqueries(uqa_sql::plan::RetainedQueryArena::capture(
        &plan.subqueries,
        &arena_resources.control(),
    )?);
    Ok(())
}

struct PreparedViewMerge<S> {
    target: uqa_core::memory::Produced<ViewMutationTarget>,
    events: super::statement_events::MergeStatementEvents,
    statement_snapshot: Option<std::sync::Arc<S>>,
}
fn prepare_view_merge<S: Clone + 'static>(
    context: &MutationStatementContext<'_, S>,
    plan: &MergePlan,
    params: &[SQLParam],
    inherited_ctes: Option<&CTEScope<S>>,
) -> Result<PreparedViewMerge<S>, SQLError> {
    let rewrite = context.mutation.rules.views;
    let scopes = context.mutation.scopes;
    let triggers = &context.mutation.preparation.referential.triggers;
    let snapshots = context.snapshots;
    let target = resolve_view_target(context, &plan.target)?;
    let analysis_scope = super::analysis::merge_analysis_scope(scopes, plan, inherited_ctes)?;
    uqa_sql::semantics::view_mutation::validate_view_merge_contract(
        rewrite,
        &target,
        plan,
        params,
        &crate::query::binding::binding_context(&analysis_scope)?,
    )?;
    let events = super::statement_events::MergeStatementEvents::from_plan(plan);
    let has_before_statement_trigger =
        events.has_before_statement_trigger(triggers, &target.canonical_name)?;
    let statement_snapshot = crate::mutation::command_scope::capture_command_read_snapshot(
        snapshots,
        inherited_ctes,
        has_before_statement_trigger,
        &plan.ctes,
    )?;
    Ok(PreparedViewMerge {
        target,
        events,
        statement_snapshot,
    })
}
