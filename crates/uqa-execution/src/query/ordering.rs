//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical output positions and ordering expression identities.

use crate::query::projection::visible_projection_source_position;
use crate::query::{OutputColumnMapping, PhysicalProjection};
use crate::{ProjectionTarget, ScalarExpr, SharedExpressionEvaluator};
use std::collections::HashSet;
use uqa_core::memory::ProductionControl;
use uqa_core::Value;
use uqa_sql::{
    plan::{ProjectionPlan, QueryBlockPlan},
    semantics::projection_columns,
    SQLError,
};

pub use uqa_sql::semantics::output_position_error;
mod targets;
pub(crate) use targets::projected_order;

/// Build collision-free physical target columns for a plain SELECT whose ORDER BY must be able to see both input columns and SELECT-list aliases. Public aliases cannot safely be appended directly: `SELECT x + 1 AS x ... ORDER BY x` must order by the output alias, while `ORDER BY x + 1` still resolves `x` against the input namespace. Each non-star target is therefore computed once under an opaque internal attribute and assigned its public label only after Sort/Limit has consumed it.
pub fn order_projection(
    projections: &[ProjectionPlan],
    input_schema: &crate::RowSchema,
) -> Result<(Vec<PhysicalProjection>, Vec<OutputColumnMapping>), SQLError> {
    let labels = projection_columns(projections);
    let mut physical = Vec::new();
    let mut output = Vec::new();
    let internal_relation = uqa_sql::ast::InternalRelationId::allocate();
    let mut next_internal_attribute = 0usize;

    for (index, projection) in projections.iter().enumerate() {
        if matches!(projection.expr, ScalarExpr::Star) {
            for (position, column) in input_schema.columns().iter().enumerate() {
                if visible_projection_source_position(input_schema, position) {
                    output.push((
                        input_schema
                            .public_name(position)
                            .unwrap_or(column)
                            .to_string(),
                        ScalarExpr::Position(position),
                    ));
                }
            }
            continue;
        }
        if let ScalarExpr::QualifiedStar(qualifier) = &projection.expr {
            let columns = input_schema.qualified_star_position_layout(qualifier);
            if columns.is_empty() {
                return Err(SQLError::UnknownTable(qualifier.to_string()));
            }
            for (column, logical, _, _) in columns {
                if logical.is_some_and(|position| {
                    !visible_projection_source_position(input_schema, position)
                }) {
                    continue;
                }
                if let Some(logical) = logical {
                    output.push((column, ScalarExpr::Position(logical)));
                    continue;
                }
                let internal = internal_relation.column(next_internal_attribute);
                next_internal_attribute += 1;
                physical.push((
                    ProjectionTarget::Internal(internal),
                    ScalarExpr::qualified_column(qualifier, &column),
                ));
                output.push((column, ScalarExpr::InternalColumn(internal)));
            }
            continue;
        }

        if let ScalarExpr::Column(source) = &projection.expr {
            if &labels[index] == source {
                if let Some(position) = input_schema.unqualified_position(source) {
                    output.push((labels[index].clone(), ScalarExpr::Position(position)));
                    continue;
                }
            }
        }
        if let ScalarExpr::QualifiedColumn { qualifier, column } = &projection.expr {
            if &labels[index] == column {
                if let Some(position) = input_schema.qualified_position(qualifier, column) {
                    output.push((labels[index].clone(), ScalarExpr::Position(position)));
                    continue;
                }
            }
        }

        let internal = internal_relation.column(next_internal_attribute);
        next_internal_attribute += 1;
        physical.push((
            ProjectionTarget::Internal(internal),
            projection.expr.clone(),
        ));
        output.push((labels[index].clone(), ScalarExpr::InternalColumn(internal)));
    }
    Ok((physical, output))
}

pub fn identity_order_columns(columns: &[String]) -> Vec<OutputColumnMapping> {
    identity_order_columns_with_control(
        columns,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary ordering columns")
    .into_uncontrolled()
    .expect("ordinary ordering columns")
}

pub(crate) fn identity_order_columns_with_control(
    columns: impl IntoIterator<Item = impl AsRef<str>>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Vec<OutputColumnMapping>>, SQLError> {
    let mut output = uqa_core::memory::ProductionVec::new(*control);
    for (position, column) in columns.into_iter().enumerate() {
        let (label, memory) = control.copy_text(column.as_ref())?.into_parts();
        output.push_produced(control.finish((label, ScalarExpr::Position(position)), memory)?)?;
    }
    Ok(output.finish()?)
}

pub fn output_selection_positions(
    schema: &crate::RowSchema,
    output: Vec<OutputColumnMapping>,
) -> Result<Vec<(String, usize)>, SQLError> {
    output
        .into_iter()
        .map(|(label, source)| {
            let position = match source {
                ScalarExpr::Position(position) if position < schema.len() => {
                    schema.physical_slot(position)
                }
                ScalarExpr::Column(column) => schema
                    .position(&column)
                    .and_then(|logical| schema.physical_slot(logical)),
                ScalarExpr::InternalColumn(column) => schema.internal_slot(column),
                _ => None,
            }
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "bound output column `{label}` is unavailable in the physical row"
                ))
            })?;
            Ok((label, position))
        })
        .collect()
}

pub fn resolve_order_expression(
    expression: &ScalarExpr,
    output_columns: &[OutputColumnMapping],
) -> Result<ScalarExpr, SQLError> {
    resolve_order_expression_ref(expression, output_columns).cloned()
}

pub fn resolve_order_expression_ref<'a>(
    expression: &'a ScalarExpr,
    output_columns: &'a [OutputColumnMapping],
) -> Result<&'a ScalarExpr, SQLError> {
    match expression {
        ScalarExpr::Literal(Value::Int(position)) => {
            let index = uqa_sql::semantics::query_output_position(
                *position,
                output_columns.len(),
                "ORDER BY",
            )?;
            Ok(&output_columns[index].1)
        }
        ScalarExpr::Column(name) => {
            let mut matches = output_columns.iter().filter(|(output, _)| output == name);
            let Some((_, physical)) = matches.next() else {
                return Ok(expression);
            };
            if matches.next().is_some() {
                return Err(SQLError::AmbiguousColumn(name.to_string()));
            }
            Ok(physical)
        }
        _ => Ok(expression),
    }
}

#[derive(Clone, Copy)]
pub struct OutputTarget {
    pub position: usize,
    pub direct: bool,
}

pub fn output_target_position(
    statement: &QueryBlockPlan,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
) -> Result<Option<OutputTarget>, SQLError> {
    output_target_position_for(
        statement,
        expression,
        output,
        "ORDER BY",
        &ProductionControl::uncontrolled(),
    )
}

pub fn distinct_output_target_position(
    statement: &QueryBlockPlan,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
) -> Result<Option<OutputTarget>, SQLError> {
    distinct_output_target_position_with_control(
        statement,
        expression,
        output,
        &ProductionControl::uncontrolled(),
    )
}

pub(crate) fn distinct_output_target_position_with_control(
    statement: &QueryBlockPlan,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
    control: &ProductionControl<'_>,
) -> Result<Option<OutputTarget>, SQLError> {
    output_target_position_for(statement, expression, output, "DISTINCT ON", control)
}

fn output_target_position_for(
    statement: &QueryBlockPlan,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
    clause: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<OutputTarget>, SQLError> {
    control.check()?;
    match expression {
        ScalarExpr::Literal(Value::Int(position)) => {
            let position =
                uqa_sql::semantics::query_output_position(*position, output.len(), clause)?;
            return Ok(Some(OutputTarget {
                position,
                direct: true,
            }));
        }
        ScalarExpr::Column(name) => {
            let mut found = None;
            for (position, (label, _)) in output.iter().enumerate() {
                control.check()?;
                if label == name && found.replace(position).is_some() {
                    return Err(SQLError::AmbiguousColumn(name.to_string()));
                }
            }
            if let Some(position) = found {
                return Ok(Some(OutputTarget {
                    position,
                    direct: true,
                }));
            }
        }
        _ => {}
    }
    if statement.projections.len() != output.len() {
        return Ok(None);
    }
    for (position, projection) in statement.projections.iter().enumerate() {
        if uqa_sql::semantics::aggregates::exprs_match_with_control(
            &projection.expr,
            expression,
            control,
        )? {
            return Ok(Some(OutputTarget {
                position,
                direct: false,
            }));
        }
    }
    Ok(None)
}

pub fn one_based_output_position(position: usize) -> Result<ScalarExpr, SQLError> {
    let position = position
        .checked_add(1)
        .and_then(|position| i64::try_from(position).ok())
        .ok_or_else(|| SQLError::Internal("SELECT output position exceeds i64".into()))?;
    Ok(ScalarExpr::Literal(Value::Int(position)))
}

fn distinct_key_expressions_match(
    statement: &QueryBlockPlan,
    left: &ScalarExpr,
    right: &ScalarExpr,
    output: &[OutputColumnMapping],
    right_is_order_by: bool,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let left_target =
        distinct_output_target_position_with_control(statement, left, output, control)?;
    let right_clause = if right_is_order_by {
        "ORDER BY"
    } else {
        "DISTINCT ON"
    };
    let right_target = output_target_position_for(statement, right, output, right_clause, control)?;
    match (left_target, right_target) {
        (Some(left), Some(right)) => Ok(left.position == right.position),
        (None, None) => uqa_sql::semantics::aggregates::exprs_match_with_control(
            resolve_order_expression_ref(left, output)?,
            resolve_order_expression_ref(right, output)?,
            control,
        ),
        _ => Ok(false),
    }
}

pub fn prior_distinct_key_index(
    statement: &QueryBlockPlan,
    index: usize,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
) -> Result<Option<usize>, SQLError> {
    prior_distinct_key_index_with_control(
        statement,
        index,
        expression,
        output,
        &ProductionControl::uncontrolled(),
    )
}

pub(crate) fn prior_distinct_key_index_with_control(
    statement: &QueryBlockPlan,
    index: usize,
    expression: &ScalarExpr,
    output: &[OutputColumnMapping],
    control: &ProductionControl<'_>,
) -> Result<Option<usize>, SQLError> {
    for (prior, candidate) in statement.distinct_on[..index].iter().enumerate() {
        if distinct_key_expressions_match(statement, candidate, expression, output, false, control)?
        {
            return Ok(Some(prior));
        }
    }
    Ok(None)
}

pub fn validate_distinct_ordering(statement: &QueryBlockPlan) -> Result<(), SQLError> {
    validate_distinct_ordering_with_control(statement, &ProductionControl::uncontrolled())
}

pub(crate) fn validate_distinct_ordering_with_control(
    statement: &QueryBlockPlan,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    if !statement.distinct || statement.order_by.is_empty() {
        return Ok(());
    }
    let labels =
        uqa_sql::semantics::projection_labels_with_control(&statement.projections, &[], control)?;
    let output = identity_order_columns_with_control(labels.iter(), control)?;
    if statement.distinct_on.is_empty() {
        if statement
            .order_by
            .iter()
            .try_fold(false, |invalid, order| {
                Ok::<_, SQLError>(
                    invalid
                        || output_target_position_for(
                            statement,
                            &order.expr,
                            &output,
                            "ORDER BY",
                            control,
                        )?
                        .is_none(),
                )
            })?
        {
            return Err(SQLError::Routine {
                sqlstate: "42P10".into(),
                message: "for SELECT DISTINCT, ORDER BY expressions must appear in select list"
                    .into(),
            });
        }
        return Ok(());
    }
    let mut matched = uqa_core::memory::ProductionVec::new(*control);
    for _ in &statement.distinct_on {
        matched.push_copy(false)?;
    }
    let mut encountered_non_distinct = false;
    for order in &statement.order_by {
        let mut order_is_distinct = false;
        for (index, expression) in statement.distinct_on.iter().enumerate() {
            if distinct_key_expressions_match(
                statement,
                expression,
                &order.expr,
                &output,
                true,
                control,
            )? {
                order_is_distinct = true;
                matched.as_mut_slice()[index] = true;
            }
        }
        if order_is_distinct {
            if encountered_non_distinct {
                return Err(distinct_on_ordering_error());
            }
        } else {
            encountered_non_distinct = true;
        }
    }
    if encountered_non_distinct && matched.iter().any(|matched| !matched) {
        return Err(distinct_on_ordering_error());
    }
    Ok(())
}

fn distinct_on_ordering_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "42P10".into(),
        message: "SELECT DISTINCT ON expressions must match initial ORDER BY expressions".into(),
    }
}

pub fn split_locking_order_projections(
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    physical: Vec<PhysicalProjection>,
) -> Result<
    (
        QueryBlockPlan,
        Vec<PhysicalProjection>,
        Vec<PhysicalProjection>,
    ),
    SQLError,
> {
    let (sort_statement, required) = order_projection_targets(statement, output, &physical)?;
    let (before_sort, after_sort) = physical
        .into_iter()
        .partition(|(target, _)| required.contains(target));
    Ok((sort_statement, before_sort, after_sort))
}

pub fn order_projection_targets(
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    physical: &[PhysicalProjection],
) -> Result<(QueryBlockPlan, HashSet<ProjectionTarget>), SQLError> {
    let projected = projected_order(
        statement,
        output,
        physical,
        &ProductionControl::uncontrolled(),
    )?;
    let mut sorted = statement.clone();
    let replacements = projected
        .replacements
        .into_uncontrolled()
        .expect("ordinary projected ordering");
    for (order, replacement) in sorted.order_by.iter_mut().zip(replacements) {
        if let Some(expression) = replacement {
            order.expr = expression;
        }
    }
    let required = physical
        .iter()
        .zip(projected.required.iter())
        .filter(|(_, required)| **required)
        .map(|((target, _), _)| target.clone())
        .collect();
    Ok((sorted, required))
}

pub fn append_row_at_time_projection<'a>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    projections: Vec<PhysicalProjection>,
    evaluator: SharedExpressionEvaluator<'a>,
) -> Box<dyn crate::PhysicalOperator + 'a> {
    if projections.is_empty() {
        return operator;
    }
    Box::new(
        crate::Project::appending_target_evaluator(operator, projections, evaluator)
            .with_row_at_a_time_input(),
    )
}

#[cfg(test)]
mod tests;
