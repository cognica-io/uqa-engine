//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! EXPLAIN uses the same target labels, ordinals and source columns as ORDER BY.

use super::{resolve, with_output_expressions, Output};
use crate::{catalog::projection::ScanExpressions, query::CTEScope};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    plan::QueryBlockPlan,
    result::explain::{ScanLayout, ScanReduction, ScanSortTarget, ScanTargets},
    routines::RoutineResolution,
    schema::columns::SystemAttribute,
    semantics::aggregates::exprs_match_with_control,
    SQLError, SQLParam, ScalarExpr,
};

pub(in crate::query) struct ScanProjection<'a> {
    pub qualify_targets: bool,
    pub expressions: ScanExpressions<'a>,
    pub settings: &'a uqa_sql::explain::ExplainSettings,
    pub schema: &'a uqa_sql::RowSchema,
    pub ordered: bool,
    pub ordered_distinct: bool,
    pub index_columns: Option<&'a [String]>,
}

pub(in crate::query) struct Description {
    pub sort_keys: Produced<Vec<String>>,
    pub presorted_key: Option<Produced<String>>,
    pub reduction: Option<ScanReduction>,
    pub targets: Option<ScanTargets>,
    pub layout: Option<ScanLayout>,
}

pub(in crate::query) fn describe_scan<S: Clone>(
    routines: &dyn RoutineResolution,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    control: ProductionControl<'_>,
    projection: ScanProjection<'_>,
) -> Result<Description, SQLError> {
    let mut keys = ProductionVec::new(control);
    let cost_targets = projection.settings.costs
        && (block.projects_input() || block.reduces_scan())
        && block.subqueries.is_empty();
    let sort = block.projects_input() && block.order_by.len() > usize::from(projection.ordered);
    if !projection.settings.verbose && !sort && !cost_targets && !block.reduces_scan() {
        return Ok(Description {
            sort_keys: keys.finish()?,
            presorted_key: None,
            reduction: None,
            targets: None,
            layout: None,
        });
    }
    with_output_expressions(routines, block, params, ctes, control, |output| {
        let mut presorted_key = None;
        if sort {
            for (position, term) in block.order_by.iter().enumerate() {
                let expr = resolve(&term.expr, output, &control)?;
                let expr = projection.expressions.target_expression(expr);
                if block.order_key_is_fixed(expr) {
                    continue;
                }
                if projection.ordered && position == 0 {
                    let (input, _) = projection.expressions.scan_value(block, expr, &control)?;
                    presorted_key = Some(control.copy_text(&input)?);
                }
                let key = projection
                    .expressions
                    .sort_key(block, term, expr, &control)?;
                keys.push_produced(control.copy_text(&key)?)?;
            }
        }
        let reduction = if !block.reduces_scan() {
            None
        } else if projection.ordered_distinct {
            Some(ScanReduction::Unique)
        } else if block.distinct {
            let mut group = ProductionVec::new(control);
            for (_, expr) in output {
                control.check()?;
                let (value, slot) = projection.expressions.scan_value(block, expr, &control)?;
                group.push_produced(match slot {
                    Some(slot) => slot,
                    None => control.copy_text(&value)?,
                })?;
            }
            Some(ScanReduction::Hashed(group.finish()?))
        } else {
            Some(ScanReduction::Plain)
        };
        let mut description = Description {
            sort_keys: keys.finish()?,
            presorted_key,
            reduction,
            targets: None,
            layout: None,
        };
        if cost_targets || projection.settings.verbose {
            let costing = cost_targets.then_some((routines, params));
            targets(
                block,
                output,
                control,
                projection,
                costing,
                &mut description,
            )?;
        }
        Ok(description)
    })
}

fn targets(
    block: &QueryBlockPlan,
    output: &[Output<'_>],
    control: ProductionControl<'_>,
    projection: ScanProjection<'_>,
    costing: Option<(&dyn RoutineResolution, &[SQLParam])>,
    description: &mut Description,
) -> Result<(), SQLError> {
    let expressions = projection
        .expressions
        .into_targets(projection.qualify_targets);
    let from_scan = block.projects_input()
        && (!description.sort_keys.is_empty()
            || block.limit.is_some()
            || block.offset.is_some()
            || !block.locking.is_empty());
    let mut values = ProductionVec::<String>::new(control);
    let mut scanned = None;
    let mut positions = ProductionVec::new(control);
    let mut inputs = (costing.is_some() && block.reduces_scan() && !block.distinct)
        .then(|| ProductionVec::new(control));
    let mut extra = ProductionVec::new(control);
    let append = |expr: &ScalarExpr, order: Option<usize>| -> Result<(), SQLError> {
        if let Some((routines, params)) = costing {
            let target = expressions.target_expression(expr);
            let column = crate::order_expression_position(projection.schema, target);
            if let Some(inputs) = inputs.as_mut() {
                collect_input_slots(target, projection.schema, inputs, &control)?;
            }
            if let Some(order) = order {
                let ty = uqa_sql::scalar_type_with_resolver_and_control(
                    expr,
                    projection.schema,
                    params,
                    Some(routines),
                    &control,
                )?;
                let (ty, memory) = ty.map_or_else(
                    || (None, control.empty_reservation()),
                    |ty| {
                        let (value, memory) = ty.into_parts();
                        (Some(value), memory)
                    },
                );
                extra
                    .push_produced(control.finish(ScanSortTarget { order, column, ty }, memory)?)?;
            } else {
                positions.push_copy(column)?;
            }
        }
        if !projection.settings.verbose {
            return Ok(());
        }
        let (rendered, parent) = expressions.scan_value(block, expr, &control)?;
        // Most parent and child targets are identical. Retain a separate
        // child list only once a computed column requires it.
        if from_scan && parent.is_some() && scanned.is_none() {
            let mut child = ProductionVec::new(control);
            for earlier in values.iter() {
                child.push_produced(control.copy_text(earlier)?)?;
            }
            scanned = Some(child);
        }
        if let Some(child) = &mut scanned {
            child.push_produced(control.copy_text(&rendered)?)?;
        }
        values.push_produced(match parent {
            Some(parent) if from_scan => parent,
            _ => control.copy_text(&rendered)?,
        })?;
        Ok(())
    };
    visit_targets(block, output, &control, append)?;
    if costing.is_some() {
        description.layout = Some(ScanLayout {
            output: positions.finish()?,
            aggregate_input: inputs.map(ProductionVec::finish).transpose()?,
            extra: extra.finish()?,
        });
    }
    if !projection.settings.verbose {
        return Ok(());
    }
    if !block.locking.is_empty() {
        let name = SystemAttribute::TupleLocation.name();
        values.push_produced(control.copy_text(name)?)?;
        if let Some(child) = &mut scanned {
            child.push_produced(control.copy_text(name)?)?;
        }
    }
    let input = if block.projects_input()
        || (block.reduces_scan() && block.distinct && projection.index_columns.is_some())
    {
        scanned.map(ProductionVec::finish).transpose()?
    } else {
        let mut columns = ProductionVec::new(control);
        for column in expressions.input_columns(projection.index_columns) {
            columns.push_produced(control.copy_text(&column)?)?;
        }
        Some(columns.finish()?)
    };
    description.targets = Some(ScanTargets {
        output: values.finish()?,
        input,
    });
    Ok(())
}

fn collect_input_slots(
    target: &ScalarExpr,
    schema: &uqa_sql::RowSchema,
    inputs: &mut ProductionVec<'_, usize>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    target.try_visit(&mut |node| -> Result<bool, SQLError> {
        control.check()?;
        if let Some(i) = crate::order_expression_position(schema, node) {
            if !inputs.contains(&i) {
                inputs.push_copy(i)?;
            }
            return Ok(false);
        }
        Ok(true)
    })
}

fn visit_targets(
    block: &QueryBlockPlan,
    output: &[Output<'_>],
    control: &ProductionControl<'_>,
    mut append: impl FnMut(&ScalarExpr, Option<usize>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    for (_, expr) in output {
        append(expr, None)?;
    }
    // Keep repeated declared targets. Add each sort-only expression once.
    'keys: for (i, term) in block.order_by.iter().enumerate() {
        let key = &term.expr;
        if crate::query::ordering::match_output_target(
            key,
            output.iter().map(|(label, _)| *label),
            output.iter().map(|(_, expr)| expr.as_ref()),
            "ORDER BY",
            control,
        )?
        .is_some()
        {
            continue;
        }
        for earlier in &block.order_by[..i] {
            if exprs_match_with_control(key, resolve(&earlier.expr, output, control)?, control)? {
                continue 'keys;
            }
        }
        append(key, Some(i))?;
    }
    Ok(())
}
