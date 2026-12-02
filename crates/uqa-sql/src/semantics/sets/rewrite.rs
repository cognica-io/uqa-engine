//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-returning and aggregate dependency expression rewrites.

use crate::plan::{ProjectionPlan, QueryBlockPlan};
use crate::{FunctionTypeResolver, RowSchema, ScalarExpr};
use crate::{SQLError, SQLParam};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_core::Value;

use super::validation::{
    expression_may_return_set, function_may_return_set, resolve_set_function_binding,
};
use super::{
    AggregateOutputProjectionPlan, GroupSetProjectionPlan, ProjectionTarget, SetFunctionCall,
    SetFunctionCatalog,
};
use crate::semantics::aggregates::{exprs_match, is_aggregate};
use crate::semantics::projection_columns;

pub fn rewrite_set_calls(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    mut expression: ScalarExpr,
    calls: &mut Vec<SetFunctionCall>,
    call_relation: crate::ast::InternalRelationId,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<ScalarExpr, SQLError> {
    SetCallRewrite {
        engine,
        resolver,
        calls,
        call_relation,
        schema,
        params,
    }
    .rewrite(&mut expression)?;
    Ok(expression)
}

struct SetCallRewrite<'a> {
    engine: &'a dyn SetFunctionCatalog,
    resolver: &'a dyn FunctionTypeResolver,
    calls: &'a mut Vec<SetFunctionCall>,
    call_relation: crate::ast::InternalRelationId,
    schema: &'a RowSchema,
    params: &'a [SQLParam],
}

impl SetCallRewrite<'_> {
    /// Return the deepest set-call level in this subtree. A parent can assign its level without scanning the accumulated call list again.
    fn rewrite(&mut self, expression: &mut ScalarExpr) -> Result<Option<usize>, SQLError> {
        let mut deepest = None;
        for child in expression.children_mut(crate::ir::children::Scope::Complete) {
            deepest = deepest.max(self.rewrite(child)?);
        }
        let ScalarExpr::Func {
            name,
            binding,
            args,
            ..
        } = expression
        else {
            return Ok(deepest);
        };
        if !function_may_return_set(
            self.engine,
            self.resolver,
            name,
            binding.as_ref(),
            args,
            self.schema,
            self.params,
        )? {
            return Ok(deepest);
        }
        let binding = resolve_set_function_binding(
            self.engine,
            self.resolver,
            name,
            binding.as_ref(),
            args,
            self.schema,
            self.params,
        )?
        .or_else(|| binding.take());
        let level = deepest.map_or(0, |level| level + 1);
        let placeholder = self.call_relation.column(self.calls.len());
        self.calls.push(SetFunctionCall {
            placeholder,
            name: std::mem::take(name),
            binding,
            args: std::mem::take(args),
            level,
        });
        *expression = ScalarExpr::InternalColumn(placeholder);
        Ok(Some(level))
    }
}

fn replace_group_set_expression(
    expression: &mut ScalarExpr,
    mappings: &[(ScalarExpr, crate::ast::InternalColumnRef)],
) {
    expression.visit_mut(&mut |node| {
        if let Some((_, column)) = mappings.iter().find(|(group, _)| exprs_match(node, group)) {
            *node = ScalarExpr::InternalColumn(*column);
        }
    });
}

pub fn prepare_group_set_projection(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    statement: &QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<Option<GroupSetProjectionPlan>, SQLError> {
    let mut groups = Vec::new();
    for expression in statement
        .group_by
        .iter()
        .chain(statement.grouping_sets.iter().flatten())
    {
        if expression_may_return_set(engine, resolver, expression, schema, params)?
            && !groups
                .iter()
                .any(|existing| exprs_match(existing, expression))
        {
            groups.push(expression.clone());
        }
    }
    if groups.is_empty() {
        return Ok(None);
    }

    let relation = crate::ast::InternalRelationId::allocate();
    let mappings = groups
        .iter()
        .enumerate()
        .map(|(index, expression)| (expression.clone(), relation.column(index)))
        .collect::<Vec<_>>();
    let projections = mappings
        .iter()
        .map(|(expression, column)| (ProjectionTarget::Internal(*column), expression.clone()))
        .collect();
    let mut rewritten = statement.clone();
    let projection_labels = projection_columns(&rewritten.projections);
    for expression in &mut rewritten.group_by {
        replace_group_set_expression(expression, &mappings);
    }
    for set in &mut rewritten.grouping_sets {
        for expression in set {
            replace_group_set_expression(expression, &mappings);
        }
    }
    for (projection, label) in rewritten.projections.iter_mut().zip(projection_labels) {
        if projection.alias.is_none() {
            projection.alias = Some(label);
        }
        replace_group_set_expression(&mut projection.expr, &mappings);
    }
    if let Some(having) = &mut rewritten.having {
        replace_group_set_expression(having, &mappings);
    }
    for order in &mut rewritten.order_by {
        replace_group_set_expression(&mut order.expr, &mappings);
    }
    for expression in &mut rewritten.distinct_on {
        replace_group_set_expression(expression, &mappings);
    }
    Ok(Some(GroupSetProjectionPlan {
        statement: rewritten,
        projections,
    }))
}

struct AggregateTargets {
    dependencies: Produced<Vec<ProjectionPlan>>,
    outputs: Produced<Vec<super::PhysicalProjection>>,
    expression_memory: Option<uqa_core::memory::MemoryReservation>,
}

fn rewrite_aggregate_dependencies(
    engine: &dyn SetFunctionCatalog,
    statement: &QueryBlockPlan,
    expression: &mut ScalarExpr,
    dependencies: &mut ProductionVec<'_, ProjectionPlan>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    control.check()?;
    let controlled = control.budget().is_some();
    let mut capture = if controlled {
        crate::semantics::aggregates::is_aggregate_with_control(engine, expression, control)?
    } else {
        is_aggregate(engine, expression)
    };
    if !capture {
        for group in statement
            .group_by
            .iter()
            .chain(statement.grouping_sets.iter().flatten())
        {
            let matches = if controlled {
                crate::semantics::aggregates::exprs_match_with_control(expression, group, control)?
            } else {
                exprs_match(expression, group)
            };
            if matches {
                capture = true;
                break;
            }
        }
    }
    if capture
        || matches!(
            expression,
            ScalarExpr::Column(_)
                | ScalarExpr::QualifiedColumn { .. }
                | ScalarExpr::Position(_)
                | ScalarExpr::InternalColumn(_)
        )
    {
        dependencies.reserve(1)?;
        let position = ScalarExpr::Position(dependencies.len());
        let expr = std::mem::replace(expression, position);
        dependencies.push_produced(control.finish(
            ProjectionPlan { expr, alias: None },
            control.empty_reservation(),
        )?)?;
    } else {
        for child in expression.children_mut(crate::ir::children::Scope::AggregateDependencies) {
            rewrite_aggregate_dependencies(engine, statement, child, dependencies, control)?;
        }
    }
    Ok(())
}

fn aggregate_targets(
    engine: &dyn SetFunctionCatalog,
    statement: &QueryBlockPlan,
    internal_targets: &[(usize, crate::ast::InternalColumnRef)],
    control: &ProductionControl<'_>,
) -> Result<AggregateTargets, SQLError> {
    let labels =
        crate::semantics::projection_labels_with_control(&statement.projections, &[], control)?;
    let mut dependencies = ProductionVec::new(*control);
    let mut outputs = ProductionVec::new(*control);
    let mut expression_memory = control.empty_reservation();
    for (index, (projection, label)) in statement.projections.iter().zip(labels.iter()).enumerate()
    {
        outputs.reserve(1)?;
        let (target, memory) = if let Some((_, column)) = internal_targets
            .iter()
            .find(|(position, _)| *position == index)
        {
            (
                ProjectionTarget::Internal(*column),
                control.empty_reservation(),
            )
        } else {
            let (name, memory) = control.copy_text(label)?.into_parts();
            (ProjectionTarget::Column(name), memory)
        };
        let (mut expression, original) = projection.expr.clone_with_control(control)?.into_parts();
        // Each subtree stays in either a dependency or its final projection. Keep their original lease with the pair until both consumers finish construction.
        expression_memory = control.combine(expression_memory, original);
        rewrite_aggregate_dependencies(
            engine,
            statement,
            &mut expression,
            &mut dependencies,
            control,
        )?;
        outputs.push_produced(control.finish((target, expression), memory)?)?;
    }
    if dependencies.is_empty() {
        dependencies.push_produced(control.finish(
            ProjectionPlan {
                expr: ScalarExpr::Literal(Value::Int(1)),
                alias: None,
            },
            control.empty_reservation(),
        )?)?;
    }
    Ok(AggregateTargets {
        dependencies: dependencies.finish()?,
        outputs: outputs.finish()?,
        expression_memory,
    })
}

/// Prepare only the grouped inputs evaluated by the physical aggregate. The final ordering operator owns the sort terms and row limits.
pub fn prepare_aggregate_operator_projection(
    engine: &dyn SetFunctionCatalog,
    statement: &QueryBlockPlan,
    internal_targets: &[(usize, crate::ast::InternalColumnRef)],
    control: &ProductionControl<'_>,
) -> Result<Produced<AggregateOutputProjectionPlan>, SQLError> {
    let targets = aggregate_targets(engine, statement, internal_targets, control)?;
    let (statement, aggregate_memory) = statement
        .aggregate_evaluation_with_projections(targets.dependencies, control)?
        .into_parts();
    let (projections, output_memory) = targets.outputs.into_parts();
    let memory = control.combine(
        targets.expression_memory,
        control.combine(aggregate_memory, output_memory),
    );
    Ok(control.finish(
        AggregateOutputProjectionPlan {
            statement,
            projections,
        },
        memory,
    )?)
}

pub fn prepare_aggregate_output_projection(
    engine: &dyn SetFunctionCatalog,
    statement: &QueryBlockPlan,
    internal_targets: &[(usize, crate::ast::InternalColumnRef)],
) -> AggregateOutputProjectionPlan {
    let control = ProductionControl::uncontrolled();
    let targets = aggregate_targets(engine, statement, internal_targets, &control)
        .expect("ordinary aggregate targets");
    let mut statement = statement.clone();
    statement.projections = targets
        .dependencies
        .into_uncontrolled()
        .expect("ordinary aggregate dependencies");
    AggregateOutputProjectionPlan {
        statement,
        projections: targets
            .outputs
            .into_uncontrolled()
            .expect("ordinary aggregate output"),
    }
}
