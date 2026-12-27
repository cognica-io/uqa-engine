//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projection placement around blocking ordering operators.

use super::limit::attach_order_limit;
use super::{build_set_projection, RelationalContext};
use crate::physical::construction::OperatorBuild;
use crate::query::projection::projection_set_batch_size;
use crate::query::row_at_a_time::RowAtATime;
use crate::query::runtime::QueryRuntimeView;
use crate::query::{CTEScope, OutputColumnMapping, PhysicalProjection};
use crate::{ProjectionTarget, SharedExpressionEvaluator};
use std::sync::Arc;
use uqa_core::Value;
use uqa_sql::semantics::sets::validation::expressions_may_return_set_with_control;
use uqa_sql::{plan::QueryBlockPlan, SQLError, SQLParam, ScalarExpr};

#[derive(Clone)]
pub struct FinalProjectionExecution<'context, 'scope, S: Clone + 'static> {
    pub context: RelationalContext<'context, S>,
    pub params: &'context [SQLParam],
    pub ctes: &'scope CTEScope<S>,
    pub runtime: QueryRuntimeView<'context>,
    pub evaluator: SharedExpressionEvaluator<'context>,
}

pub use crate::query::ordering::*;
mod streaming;
pub(super) use streaming::attach_prepared_order;

pub fn attach_final_projection_order<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    ordering: (&QueryBlockPlan, &[OutputColumnMapping]),
    projections: Vec<PhysicalProjection>,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let (statement, output) = ordering;
        let resources = execution.context.expressions.production_resources()?;
        let control = resources.control();
        let type_resolver = execution.context.expression_scope(execution.ctes)?;
        let returns_set = expressions_may_return_set_with_control(
            execution.context.catalog,
            type_resolver.as_ref(),
            projections.iter().map(|(_, expression)| expression),
            operator.row_schema(),
            execution.params,
            &control,
        )?;
        if !statement.order_by.is_empty() && !returns_set {
            let mut inputs = uqa_core::memory::ProductionVec::new(control);
            for _ in &projections {
                inputs.push_copy(false)?;
            }
            let (mut inputs, _memory) = inputs.finish()?.into_parts();
            select_sort_inputs(
                &mut inputs,
                &projections,
                operator.row_schema(),
                statement,
                &execution,
                &control,
            )?;
            if inputs.contains(&false) {
                return operator.attach(|input| {
                    attach_deferred_order_projection(
                        input,
                        statement,
                        output,
                        projections,
                        &inputs,
                        execution,
                    )
                });
            }
        }
        let FinalProjectionExecution {
            context,
            params,
            ctes,
            runtime,
            evaluator,
        } = execution;
        let batch_size = projection_set_batch_size(statement, ctes);
        if returns_set {
            operator.attach(|input| {
                build_set_projection(
                    input,
                    context,
                    params,
                    ctes,
                    Arc::clone(&evaluator),
                    crate::query::set_projection::SetProjectionOutput {
                        projections,
                        pass_through: false,
                        batch_size,
                    },
                )
            })?;
        } else {
            if batch_size == 1 {
                operator.attach(|input| RowAtATime::with_control(input, &control))?;
            }
            let work_mem = runtime.work_mem_bytes()?;
            operator.attach(|input| {
                let projections = projections.iter().map(|projection| {
                    crate::query::projection::copy_physical_projection(projection, &control)
                });
                crate::Project::with_owned_target_evaluator(
                    input,
                    projections,
                    Arc::clone(&evaluator),
                    &control,
                )?
                .with_memory_budget(work_mem)
                .into_boxed(&control)
            })?;
        }
        operator.attach(|input| {
            attach_order_limit(
                input, statement, output, context, params, ctes, runtime, evaluator, None,
            )
        })
    })
}

/// Keys are already marked. Preserve evaluation of inexpensive targets below the sort, including any errors their evaluation raises there.
fn select_sort_inputs<S: Clone + 'static>(
    required: &mut [bool],
    projections: &[PhysicalProjection],
    schema: &crate::RowSchema,
    statement: &QueryBlockPlan,
    execution: &FinalProjectionExecution<'_, '_, S>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<(), SQLError> {
    if let Some(analysis) = execution.context.expressions.projection_analysis() {
        for (input, (_, expression)) in required.iter_mut().zip(projections) {
            if !*input {
                *input = !analysis.postpone_sort_target(
                    expression,
                    execution.params,
                    schema,
                    statement.limit.is_some(),
                    control,
                )?;
            }
        }
    }
    Ok(())
}

fn attach_deferred_order_projection<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    projections: Vec<PhysicalProjection>,
    inputs: &[bool],
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let resources = execution.context.expressions.production_resources()?;
        let control = resources.control();
        let mut prepared =
            prepare_deferred_order_projection(statement, output, projections, &control)?;
        let runtime = execution.runtime;
        let work_mem = runtime.work_mem_bytes()?;
        let evaluator = Arc::clone(&execution.evaluator);
        operator.attach(|input| {
            crate::Project::appending_owned_targets(
                input,
                prepared.sort_projections,
                Arc::clone(&evaluator),
                &control,
            )?
            .with_memory_budget(work_mem)
            .into_boxed(&control)
        })?;
        // Keep sort attributes available through WITH TIES. Read the computed targets by their internal slots at the final output boundary.
        let relation = uqa_sql::ast::InternalRelationId::allocate();
        let mut deferred = uqa_core::memory::ProductionVec::new(control);
        let mut early = uqa_core::memory::ProductionVec::new(control);
        for (index, (_, expression)) in prepared.projections.iter_mut().enumerate() {
            if matches!(
                expression,
                ScalarExpr::InternalColumn(_) | ScalarExpr::Position(_)
            ) {
                continue;
            }
            let column = relation.column(index);
            let targets = if inputs[index] {
                &mut early
            } else {
                &mut deferred
            };
            targets.reserve(1)?;
            let value = std::mem::replace(expression, ScalarExpr::InternalColumn(column));
            targets.push_produced(control.finish(
                (ProjectionTarget::Internal(column), value),
                control.empty_reservation(),
            )?)?;
        }
        streaming::attach_scalar_order_targets(operator, early.iter(), &execution, true, &control)?;
        operator.attach(|input| {
            super::limit::attach_projected_slice(
                input,
                super::limit::OrderedSlice {
                    replacements: &prepared.replacements,
                    ..statement.into()
                },
                &[],
                execution.clone(),
                None,
                false,
                |operator| {
                    streaming::attach_scalar_order_targets(
                        operator,
                        deferred.iter(),
                        &execution,
                        false,
                        &control,
                    )
                },
            )
        })?;
        let work_mem = runtime.work_mem_bytes()?;
        operator.attach(|input| {
            let projections = prepared
                .projections
                .iter()
                .map(|p| crate::query::projection::copy_physical_projection(p, &control));
            crate::Project::with_owned_target_evaluator(input, projections, evaluator, &control)?
                .with_memory_budget(work_mem)
                .into_boxed(&control)
        })
    })
}

type SortProjection = (
    uqa_core::memory::Produced<ProjectionTarget>,
    uqa_sql::plan::OwnedScalarExpr,
);

pub(super) struct PreparedDeferredOrderProjection {
    pub(super) replacements: uqa_core::memory::Produced<Vec<Option<ScalarExpr>>>,
    pub(super) sort_projections: uqa_core::memory::Produced<Vec<SortProjection>>,
    pub(super) projections: Vec<PhysicalProjection>,
}

pub(super) fn prepare_deferred_order_projection(
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    mut projections: Vec<PhysicalProjection>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<PreparedDeferredOrderProjection, SQLError> {
    use uqa_core::memory::ProductionVec;
    use uqa_sql::semantics::aggregates::exprs_match_with_control;
    let relation = uqa_sql::ast::InternalRelationId::allocate();
    let mut sort_projections = ProductionVec::<SortProjection>::new(*control);
    let mut targets = ProductionVec::<Option<usize>>::new(*control);
    let mut replacements = ProductionVec::new(*control);
    for order in &statement.order_by {
        control.check()?;
        let resolved = resolve_order_expression_with_control(&order.expr, output, control)?;
        let mut target = match &order.expr {
            ScalarExpr::Literal(Value::Int(position)) => usize::try_from(*position)
                .ok()
                .and_then(|position| position.checked_sub(1)),
            ScalarExpr::Column(name) => output.iter().position(|(label, _)| label == name),
            _ => None,
        };
        if target.is_none() {
            for (index, (target_name, projected)) in projections.iter().enumerate() {
                if matches!((target_name, resolved), (ProjectionTarget::Internal(column), ScalarExpr::InternalColumn(required)) if column == required)
                    || exprs_match_with_control(projected, resolved, control)?
                {
                    target = Some(index);
                    break;
                }
            }
        }
        let target = target.filter(|position| *position < projections.len());
        let expression = target.map_or(resolved, |position| &projections[position].1);
        let mut existing = None;
        for (index, (previous, (_, captured))) in
            targets.iter().zip(sort_projections.iter()).enumerate()
        {
            control.check()?;
            if target == *previous
                && (target.is_some() || exprs_match_with_control(captured, expression, control)?)
            {
                existing = Some(index);
                break;
            }
        }
        let index = if let Some(index) = existing {
            index
        } else {
            let index = sort_projections.len();
            sort_projections.reserve(1)?;
            targets.push_copy(target)?;
            let capture = control.finish(
                ProjectionTarget::Internal(relation.column(index)),
                control.empty_reservation(),
            )?;
            let projection =
                crate::query::projection::owned_physical_projection(capture, expression, control)?;
            sort_projections
                .push_produced(control.finish(projection, control.empty_reservation())?)?;
            index
        };
        let column = relation.column(index);
        replacements.push_produced(control.finish(
            Some(ScalarExpr::InternalColumn(column)),
            control.empty_reservation(),
        )?)?;
        if let Some(target) = target {
            projections[target].1 = ScalarExpr::InternalColumn(column);
        }
    }
    Ok(PreparedDeferredOrderProjection {
        replacements: replacements.finish()?,
        sort_projections: sort_projections.finish()?,
        projections,
    })
}
