//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projection and HAVING evaluation for one finalized aggregate group.

use super::{
    aggregate_slot_index, compile_group_slots, compile_having_aggregate_slots,
    compile_projection_aggregate_slots, contains_aggregate, eval_scalar, expr_references_columns,
    exprs_match, AggregateAccumulator, PlanSubqueryArena, QueryBlockPlan, QueryExpressionContext,
    SQLError, SQLParam, ScalarEvalContext, ScalarExpr, SpillBuffer, Value,
};
use crate::{Batch, OwnedPhysicalRow, PhysicalRow, RowSchema};
use uqa_sql::expr::RowLookup;

pub(super) mod outer;

pub(super) struct AggregateOutputPlan {
    outer: Option<std::sync::Arc<OwnedPhysicalRow>>,
    slot_relation: uqa_sql::ast::InternalRelationId,
    finalizers: Vec<AggregateFinalizer>,
    projections: Vec<AggregateProjectionPlan>,
    having: Option<AggregateExpressionPlan>,
}

struct AggregateFinalizer {
    name: uqa_sql::ast::CallName,
    args: Vec<ScalarExpr>,
}

enum AggregateProjectionPlan {
    Evaluate(Box<AggregateExpressionPlan>),
    GroupValue(usize),
    Null,
    Invalid(usize),
}

struct AggregateExpressionPlan {
    expression: crate::scalar::PreparedExpressions<ScalarExpr>,
    uses_group_row: bool,
}

impl AggregateOutputPlan {
    #[expect(
        clippy::too_many_lines,
        reason = "preserves aggregate NULL and type order"
    )]
    pub(super) fn compile(
        context: &dyn QueryExpressionContext,
        statement: &QueryBlockPlan,
        aggregate_targets: &[ScalarExpr],
        relaxed: bool,
        input_schema: &RowSchema,
        params: &[SQLParam],
        outer: Option<&outer::AggregateOuterRow>,
    ) -> Result<Self, SQLError> {
        let finalizers = aggregate_targets
            .iter()
            .map(|target| match target {
                ScalarExpr::Func { name, args, .. } => Ok(AggregateFinalizer {
                    name: name.clone(),
                    args: args.clone(),
                }),
                _ => Err(SQLError::Internal(
                    "aggregate target is not a function".into(),
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;

        let slot_relation = uqa_sql::ast::InternalRelationId::allocate();
        let bound_groups = statement
            .group_by
            .iter()
            .map(|group| {
                crate::bind_type_introspection_with_resolver(
                    group.clone(),
                    input_schema,
                    params,
                    context,
                )
            })
            .collect::<Vec<_>>();
        let mut aggregate_cursor = 0;
        let projections = statement
            .projections
            .iter()
            .enumerate()
            .map(|(projection_index, projection)| {
                let first_aggregate = aggregate_cursor;
                let contained_aggregate = contains_aggregate(context, &projection.expr);
                let expression = crate::bind_type_introspection_with_resolver(
                    projection.expr.clone(),
                    input_schema,
                    params,
                    context,
                );
                let expression = compile_projection_aggregate_slots(
                    context,
                    &expression,
                    slot_relation,
                    &mut aggregate_cursor,
                )?;
                let expression = compile_group_slots(
                    &expression,
                    &bound_groups,
                    slot_relation,
                    finalizers.len(),
                )?;
                if aggregate_cursor != first_aggregate
                    || contained_aggregate
                    || !expr_references_columns(&projection.expr)
                    || outer::uses_finalized_inputs(&expression, input_schema, outer, slot_relation)
                {
                    let uses_group_row = references_external_row(&expression, slot_relation);
                    return Ok(AggregateProjectionPlan::Evaluate(Box::new(
                        AggregateExpressionPlan {
                            expression: crate::scalar::PreparedExpressions::scalar(expression),
                            uses_group_row,
                        },
                    )));
                }
                if let Some(index) = statement
                    .group_by
                    .iter()
                    .position(|group| exprs_match(&projection.expr, group))
                {
                    return Ok(AggregateProjectionPlan::GroupValue(index));
                }
                if relaxed {
                    Ok(AggregateProjectionPlan::Null)
                } else {
                    Ok(AggregateProjectionPlan::Invalid(projection_index))
                }
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        if aggregate_cursor > finalizers.len() {
            return Err(SQLError::Internal(
                "aggregate projection slots exceed accumulator plan".into(),
            ));
        }

        let having = statement
            .having
            .as_ref()
            .map(|having| {
                let having = crate::bind_type_introspection_with_resolver(
                    having.clone(),
                    input_schema,
                    params,
                    context,
                );
                let expression = compile_having_aggregate_slots(
                    context,
                    &having,
                    slot_relation,
                    aggregate_targets,
                )?;
                let expression = compile_group_slots(
                    &expression,
                    &bound_groups,
                    slot_relation,
                    finalizers.len(),
                )?;
                let uses_group_row = references_external_row(&expression, slot_relation);
                Ok::<_, SQLError>(AggregateExpressionPlan {
                    expression: crate::scalar::PreparedExpressions::scalar(expression),
                    uses_group_row,
                })
            })
            .transpose()?;

        Ok(Self {
            outer: outer.map(|outer| std::sync::Arc::clone(&outer.row)),
            slot_relation,
            finalizers,
            projections,
            having,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct GroupOutputScope<'a> {
    pub(super) group_by: &'a [ScalarExpr],
    pub(super) subqueries: &'a [uqa_sql::plan::QueryPlan],
}

impl<'a> From<&'a QueryBlockPlan> for GroupOutputScope<'a> {
    fn from(block: &'a QueryBlockPlan) -> Self {
        Self {
            group_by: &block.group_by,
            subqueries: &block.subqueries,
        }
    }
}

pub(super) fn finish_group(
    context: &dyn QueryExpressionContext,
    scope: GroupOutputScope<'_>,
    output_plan: &AggregateOutputPlan,
    mut accumulators: Vec<AggregateAccumulator>,
    group_values: &[Value],
    labels: &[String],
    params: &[SQLParam],
) -> Result<Option<Vec<Value>>, SQLError> {
    let result = (|| {
        if accumulators.len() != output_plan.finalizers.len() {
            return Err(SQLError::Internal(format!(
                "aggregate accumulator count {} does not match output plan {}",
                accumulators.len(),
                output_plan.finalizers.len()
            )));
        }
        let aggregate_values = output_plan
            .finalizers
            .iter()
            .zip(&mut accumulators)
            .map(|(finalizer, accumulator)| {
                super::finalize::finish_aggregate(
                    &finalizer.name,
                    accumulator,
                    &finalizer.args,
                    uqa_sql::expr::EngineHook::enum_labels(context),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let hook = context;
        let subquery_arena = PlanSubqueryArena::new(scope.subqueries, Some(hook));
        debug_assert_eq!(labels.len(), output_plan.projections.len());
        let mut group_row = None;
        let mut values = Vec::with_capacity(output_plan.projections.len());

        for projection in &output_plan.projections {
            match projection {
                AggregateProjectionPlan::Evaluate(plan) => {
                    let row = plan
                        .uses_group_row
                        .then(|| {
                            group_row.get_or_insert_with(|| {
                                outer::group_row(
                                    scope.group_by,
                                    group_values,
                                    output_plan.outer.as_deref(),
                                )
                            })
                        })
                        .map(|row| &*row);
                    let lookup = AggregateOutputLookup {
                        aggregate_values: &aggregate_values,
                        group_values,
                        slot_relation: output_plan.slot_relation,
                        row,
                    };
                    let mut context = ScalarEvalContext::from_row_lookup(&lookup, params)
                        .with_function_hook(hook)
                        .with_subquery_runner(&subquery_arena);
                    if let Some(row) = row {
                        context = context.with_physical_outer_row(&row.schema, &row.row);
                    }
                    values.push(eval_scalar(
                        &plan.expression,
                        &context.with_function_states(plan.expression.calls()),
                    )?);
                }
                AggregateProjectionPlan::GroupValue(index) => {
                    values.push(group_values.get(*index).cloned().unwrap_or(Value::Null));
                }
                AggregateProjectionPlan::Null => values.push(Value::Null),
                AggregateProjectionPlan::Invalid(index) => {
                    let label = labels.get(*index).map_or("?", String::as_str);
                    return Err(SQLError::Unsupported(format!(
                        "non-aggregated projection `{label}` must appear in GROUP BY"
                    )));
                }
            }
        }

        if let Some(having) = output_plan.having.as_ref() {
            let having_row = having.uses_group_row.then(|| {
                group_row.take().unwrap_or_else(|| {
                    outer::group_row(scope.group_by, group_values, output_plan.outer.as_deref())
                })
            });
            let lookup = AggregateOutputLookup {
                aggregate_values: &aggregate_values,
                group_values,
                slot_relation: output_plan.slot_relation,
                row: having_row.as_ref(),
            };
            let mut context = ScalarEvalContext::from_row_lookup(&lookup, params)
                .with_function_hook(hook)
                .with_subquery_runner(&subquery_arena);
            if let Some(row) = having_row.as_ref() {
                context = context.with_physical_outer_row(&row.schema, &row.row);
            }
            if !uqa_sql::expr::truthy(&eval_scalar(
                &having.expression,
                &context.with_function_states(having.expression.calls()),
            )?)? {
                return Ok(None);
            }
        }
        Ok(Some(values))
    })();
    super::state::with_cleanup(result, super::state::close_accumulators(&mut accumulators))
}

struct AggregateOutputLookup<'a> {
    aggregate_values: &'a [Value],
    group_values: &'a [Value],
    slot_relation: uqa_sql::ast::InternalRelationId,
    row: Option<&'a OwnedPhysicalRow>,
}

impl RowLookup for AggregateOutputLookup<'_> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.row.and_then(|row| row.column(name))
    }

    fn column_is_ambiguous(&self, name: &str) -> bool {
        self.row.is_some_and(|row| row.column_is_ambiguous(name))
    }

    fn qualified_column(&self, qualifier: &str, column: &str) -> Option<&Value> {
        self.row
            .and_then(|row| row.qualified_column(qualifier, column))
    }

    fn qualified_column_is_ambiguous(&self, qualifier: &str, column: &str) -> bool {
        self.row
            .is_some_and(|row| row.qualified_column_is_ambiguous(qualifier, column))
    }

    fn internal_column(&self, column: uqa_sql::ast::InternalColumnRef) -> Option<&Value> {
        aggregate_slot_index(column, self.slot_relation)
            .and_then(|index| {
                self.aggregate_values.get(index).or_else(|| {
                    index
                        .checked_sub(self.aggregate_values.len())
                        .and_then(|index| self.group_values.get(index))
                })
            })
            .or_else(|| self.row.and_then(|row| row.internal_column(column)))
    }

    fn score_source(&self, qualifier: Option<&str>) -> Option<&Value> {
        self.row.and_then(|row| row.score_source(qualifier))
    }

    fn score_source_is_ambiguous(&self, qualifier: Option<&str>) -> bool {
        self.row
            .is_some_and(|row| row.score_source_is_ambiguous(qualifier))
    }

    fn visit_columns(&self, visitor: &mut dyn FnMut(&str, &Value)) {
        if let Some(row) = self.row {
            row.visit_columns(visitor);
        }
    }
}

fn references_external_row(
    expression: &ScalarExpr,
    aggregate_relation: uqa_sql::ast::InternalRelationId,
) -> bool {
    let nested = |expression| references_external_row(expression, aggregate_relation);
    match expression {
        ScalarExpr::InternalColumn(column) => column.relation() != aggregate_relation,
        ScalarExpr::Func { args, filter, .. } | ScalarExpr::WindowCall { args, filter, .. } => {
            args.iter().any(nested) || filter.as_deref().is_some_and(nested)
        }
        ScalarExpr::Array(items)
        | ScalarExpr::Row(items)
        | ScalarExpr::CompositeRow { items, .. }
        | ScalarExpr::And(items)
        | ScalarExpr::Or(items) => items.iter().any(nested),
        ScalarExpr::Binary { lhs, rhs, .. } => nested(lhs) || nested(rhs),
        ScalarExpr::Not(inner)
        | ScalarExpr::UnaryMinus(inner)
        | ScalarExpr::Cast { expr: inner, .. }
        | ScalarExpr::Collated { expr: inner, .. } => nested(inner),
        ScalarExpr::IsNull { expr, .. } => nested(expr),
        ScalarExpr::Between { expr, low, high } => nested(expr) || nested(low) || nested(high),
        ScalarExpr::InList { expr, list, .. } => nested(expr) || list.iter().any(nested),
        ScalarExpr::Case {
            base,
            when,
            else_branch,
        } => {
            base.as_deref().is_some_and(nested)
                || when
                    .iter()
                    .any(|(condition, result)| nested(condition) || nested(result))
                || else_branch.as_deref().is_some_and(nested)
        }
        ScalarExpr::Star
        | ScalarExpr::QualifiedStar(_)
        | ScalarExpr::Position(_)
        | ScalarExpr::QualifiedColumn { .. }
        | ScalarExpr::Column(_)
        | ScalarExpr::ScalarSubquery(_)
        | ScalarExpr::ArraySubquery(_)
        | ScalarExpr::Exists { .. }
        | ScalarExpr::InSubquery { .. }
        | ScalarExpr::QuantifiedSubquery { .. } => true,
        ScalarExpr::Default
        | ScalarExpr::Literal(_)
        | ScalarExpr::TypedLiteral { .. }
        | ScalarExpr::RetainedLiteral(_)
        | ScalarExpr::Param(_) => false,
    }
}

pub(super) fn push_output_row(
    output: &mut SpillBuffer,
    output_schema: &RowSchema,
    pending: &mut Vec<PhysicalRow>,
    values: Vec<Value>,
) -> Result<(), SQLError> {
    pending.push(PhysicalRow::from_values(values));
    if pending.len() == crate::batch::DEFAULT_BATCH_SIZE {
        output
            .push(Batch::from_physical_rows(
                output_schema.clone(),
                std::mem::take(pending),
            ))
            .map_err(super::sort_fallback::exec_to_sql_error)?;
        *pending = Vec::with_capacity(crate::batch::DEFAULT_BATCH_SIZE);
    }
    Ok(())
}

pub(super) fn flush_output_rows(
    output: &mut SpillBuffer,
    output_schema: &RowSchema,
    pending: &mut Vec<PhysicalRow>,
) -> Result<(), SQLError> {
    if !pending.is_empty() {
        output
            .push(Batch::from_physical_rows(
                output_schema.clone(),
                std::mem::take(pending),
            ))
            .map_err(super::sort_fallback::exec_to_sql_error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
