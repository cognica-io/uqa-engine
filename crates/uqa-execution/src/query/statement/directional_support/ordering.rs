//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Identify projection and window operators that remain above final ordering.

use crate::{
    query::{
        binding::bind_source_plan_schema,
        ordering::{
            direct_output_position,
            target_layout::{self, OutputSource},
        },
        CTEScope,
    },
    BackwardScanSupport,
};
use std::borrow::Cow;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::{
    ast::NullsOrder,
    plan::QueryBlockPlan,
    routines::RoutineResolution,
    semantics::{
        aggregates::exprs_match_with_control, projection_labels_with_control,
        sets::static_setness::expression_may_return_set_statically_with_control,
    },
    SQLError, SQLParam, ScalarExpr,
};

mod constants;
mod scan;
pub(in crate::query) use scan::{describe_scan, ScanProjection};

type Output<'a> = (&'a str, Cow<'a, ScalarExpr>);

fn resolve<'a>(
    expression: &'a ScalarExpr,
    output: &'a [Output<'_>],
    control: &ProductionControl<'_>,
) -> Result<&'a ScalarExpr, SQLError> {
    let position = direct_output_position(
        expression,
        output.iter().map(|(name, _)| *name),
        "ORDER BY",
        control,
    )?;
    Ok(position.map_or(expression, |index| output[index].1.as_ref()))
}

pub(super) fn projections_return_set(
    catalog: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    for projection in &block.projections {
        if expression_may_return_set_statically_with_control(catalog, &projection.expr, control)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn with_output_expressions<S: Clone, T>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    control: ProductionControl<'_>,
    inspect: impl FnOnce(&[Output<'_>]) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    let labels = projection_labels_with_control(&block.projections, &[], &control)?;
    let expands = block
        .projections
        .iter()
        .any(|p| matches!(p.expr, ScalarExpr::Star | ScalarExpr::QualifiedStar(_)));
    let schema = if expands {
        Some(block.from.as_ref().map_or_else(
            || Ok(crate::RowSchema::default()),
            |source| bind_source_plan_schema(routines, source, params, ctes, None, &control),
        )?)
    } else {
        None
    };
    let mut output = ProductionVec::new(control);
    if let Some(schema) = &schema {
        target_layout::visit(
            &block.projections,
            &labels,
            schema,
            &control,
            |label, source| {
                output.reserve(1)?;
                let (expression, memory) = match source {
                    OutputSource::Declared(expression) => {
                        (Cow::Borrowed(expression), control.empty_reservation())
                    }
                    _ => {
                        let (expression, memory) =
                            source.source_expression(schema, &control)?.into_parts();
                        (Cow::Owned(expression), memory)
                    }
                };
                output.push_produced(control.finish((label, expression), memory)?)?;
                Ok(())
            },
        )?;
    } else {
        for (label, projection) in labels.iter().zip(&block.projections) {
            output.push_produced(control.finish(
                (label, Cow::Borrowed(&projection.expr)),
                control.empty_reservation(),
            )?)?;
        }
    }
    inspect(&output)
}

/// Resolve the same output labels, ordinals and expanded stars that feed
/// ORDER BY before deciding whether a direct scan supplies the requested key.
pub(in crate::query) fn orders_by_key<S: Clone>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    schema: &crate::RowSchema,
    key: &str,
    control: ProductionControl<'_>,
) -> Result<bool, SQLError> {
    Ok(ordered_key(routines, block, params, ctes, schema, control)? == Some((key, false)))
}

pub(in crate::query) fn ordered_key<'a, S: Clone>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    schema: &'a crate::RowSchema,
    control: ProductionControl<'_>,
) -> Result<Option<(&'a str, bool)>, SQLError> {
    let [term, ..] = block.order_by.as_slice() else {
        return Ok(None);
    };
    if !block.projects_input() {
        return Ok(None);
    }
    with_output_expressions(routines, block, params, ctes, control, |output| {
        let expression = resolve(&term.expr, output, &control)?;
        let position = crate::order_expression_position(schema, expression);
        Ok(position
            .and_then(|index| schema.public_name(index))
            .map(|key| (key, term.descending)))
    })
}

/// Keep all original targets and their validation even when no physical
/// ordering work remains after the scan restriction.
pub(in crate::query) fn scan_order_is_fixed<S: Clone>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    control: ProductionControl<'_>,
) -> Result<bool, SQLError> {
    if !block.projects_input()
        || uqa_sql::semantics::mutation_inputs::point_lookup_input(block.r#where.as_ref()).is_none()
    {
        return Ok(false);
    }
    with_output_expressions(routines, block, params, ctes, control, |output| {
        for term in &block.order_by {
            if !block.order_key_is_fixed(resolve(&term.expr, output, &control)?) {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

pub(super) fn ordered_support<S: Clone>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    returns_set: bool,
    control: ProductionControl<'_>,
) -> Result<Option<BackwardScanSupport>, SQLError> {
    if block.order_by.is_empty() {
        return Ok(None);
    }
    with_output_expressions(routines, block, params, ctes, control, |output| {
        let mut effective = false;
        for term in &block.order_by {
            let expression = resolve(&term.expr, output, &control)?;
            if !block.order_key_is_fixed(expression)
                && !constants::constant_expression(
                    routines,
                    expression,
                    block.from.as_ref(),
                    params,
                    ctes,
                    control,
                )?
            {
                effective = true;
                break;
            }
        }
        if !effective {
            return Ok(None);
        }
        if returns_set {
            let mut ordered_set = false;
            for term in &block.order_by {
                if expression_may_return_set_statically_with_control(
                    routines,
                    resolve(&term.expr, output, &control)?,
                    &control,
                )? {
                    ordered_set = true;
                    break;
                }
            }
            if !ordered_set {
                return Ok(Some(BackwardScanSupport::Unsupported));
            }
        }
        if matches!(block.compute, uqa_sql::plan::ComputePlan::Window)
            && window_preserves_order(block, output, &control)?
        {
            return Ok(Some(BackwardScanSupport::Unsupported));
        }
        Ok((returns_set
            || !matches!(block.compute, uqa_sql::plan::ComputePlan::Project)
            || block.from.is_some())
        .then_some(BackwardScanSupport::Native))
    })
}

fn window_preserves_order(
    block: &QueryBlockPlan,
    output: &[Output<'_>],
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let mut required = ProductionVec::new(*control);
    for order in &block.order_by {
        required.push_copy((
            resolve(&order.expr, output, control)?,
            order.descending,
            order.nulls,
        ))?;
    }
    for projection in &block.projections {
        if projection
            .expr
            .try_any_node(|expression| -> Result<bool, SQLError> {
                control.check()?;
                let ScalarExpr::WindowCall { spec, .. } = expression else {
                    return Ok(false);
                };
                if required.len() > spec.partition_by.len() + spec.order_by.len() {
                    return Ok(false);
                }
                let window_order = spec
                    .partition_by
                    .iter()
                    .map(|expr| (expr, false, None))
                    .chain(
                        spec.order_by
                            .iter()
                            .map(|order| (&order.expr, order.descending, order.nulls)),
                    );
                for ((key, descending, nulls), (existing, existing_descending, existing_nulls)) in
                    required.iter().zip(window_order)
                {
                    if *descending != existing_descending
                        || effective_nulls(*descending, *nulls)
                            != effective_nulls(existing_descending, existing_nulls)
                        || !exprs_match_with_control(key, existing, control)?
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            })?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn effective_nulls(descending: bool, nulls: Option<NullsOrder>) -> NullsOrder {
    nulls.unwrap_or(if descending {
        NullsOrder::First
    } else {
        NullsOrder::Last
    })
}
