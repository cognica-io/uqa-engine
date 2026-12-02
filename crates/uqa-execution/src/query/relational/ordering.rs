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
use crate::query::{CteScope, OutputColumnMapping, PhysicalProjection};
use crate::{ProjectionTarget, SharedExpressionEvaluator};
use std::sync::Arc;
use uqa_core::Value;
use uqa_sql::semantics::sets::validation::expressions_may_return_set_with_control;
use uqa_sql::{plan::QueryBlockPlan, SQLError, SQLParam, ScalarExpr};

#[derive(Clone)]
pub struct FinalProjectionExecution<'context, 'scope, S: Clone + 'static> {
    pub context: RelationalContext<'context, S>,
    pub params: &'context [SQLParam],
    pub ctes: &'scope CteScope<S>,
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
        if execution.ctes.streams_command_progress()
            && !statement.order_by.is_empty()
            && !returns_set
        {
            return operator.attach(|input| {
                attach_deferred_order_projection(input, statement, output, projections, execution)
            });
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
                operator.wrap(|input| Box::new(RowAtATime::new(input)));
            }
            let work_mem = runtime.work_mem_bytes()?;
            operator.attach(|input| {
                let projections = projections.iter().map(|projection| {
                    crate::query::projection::copy_physical_projection(projection, &control)
                });
                Ok(Box::new(
                    crate::Project::with_owned_target_evaluator(
                        input,
                        projections,
                        Arc::clone(&evaluator),
                        &control,
                    )?
                    .with_memory_budget(work_mem),
                ))
            })?;
        }
        operator.attach(|input| {
            attach_order_limit(
                input, statement, output, context, params, ctes, runtime, evaluator, None,
            )
        })
    })
}

fn attach_deferred_order_projection<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    projections: Vec<PhysicalProjection>,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let resources = execution.context.expressions.production_resources()?;
        let control = resources.control();
        let prepared = prepare_deferred_order_projection(statement, output, projections, &control)?;
        let runtime = execution.runtime;
        let work_mem = runtime.work_mem_bytes()?;
        let evaluator = Arc::clone(&execution.evaluator);
        operator.attach(|input| {
            Ok(Box::new(
                crate::Project::appending_owned_targets(
                    input,
                    prepared.sort_projections,
                    Arc::clone(&evaluator),
                    &control,
                )?
                .with_memory_budget(work_mem),
            ))
        })?;
        operator.attach(|input| {
            super::limit::attach_ordered_slice(
                input,
                super::limit::OrderedSlice {
                    replacements: &prepared.replacements,
                    ..statement.into()
                },
                &[],
                execution,
                None,
                false,
            )
        })?;
        operator.wrap(|input| Box::new(RowAtATime::new(input)));
        let work_mem = runtime.work_mem_bytes()?;
        operator.attach(|input| {
            let projections = prepared
                .projections
                .iter()
                .map(|p| crate::query::projection::copy_physical_projection(p, &control));
            Ok(Box::new(
                crate::Project::with_owned_target_evaluator(
                    input,
                    projections,
                    evaluator,
                    &control,
                )?
                .with_memory_budget(work_mem),
            ))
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
