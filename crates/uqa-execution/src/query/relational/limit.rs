//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered slicing and `FETCH ... WITH TIES` physical operators.

use super::ordering::resolve_order_expression_ref;
use super::row_count::{resolve_fetch_limit_with_ties, resolve_limit_offset_with_ctes};
use super::RelationalContext;
use crate::physical::construction::OperatorBuild;
use crate::query::projection::physical_work_mem_bytes;
use crate::query::runtime::QueryRuntimeView;
use crate::query::{CteScope, OutputColumnMapping};
use crate::relational::SortKeyRef;
use crate::SharedExpressionEvaluator;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{plan::QueryBlockPlan, SQLError, SQLParam};

#[cfg(test)]
mod tests;

#[expect(
    clippy::too_many_arguments,
    reason = "keeps SELECT scope inputs aligned"
)]
pub fn attach_order_limit<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    context: RelationalContext<'a, S>,
    params: &'a [SQLParam],
    ctes: &CteScope<S>,
    runtime: QueryRuntimeView<'a>,
    evaluator: SharedExpressionEvaluator<'a>,
    recheck_source: Option<crate::query::recheck_source::LockRowsRecheckInput<'_, S>>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    attach_ordered_slice(
        operator,
        statement,
        output_columns,
        context,
        params,
        ctes,
        runtime,
        evaluator,
        recheck_source,
        false,
    )
}

pub(super) fn attach_presorted_limit<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    execution: super::ordering::FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    attach_ordered_slice(
        operator,
        statement,
        output_columns,
        execution.context,
        execution.params,
        execution.ctes,
        execution.runtime,
        execution.evaluator,
        None,
        true,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps SELECT scope and established ordering explicit"
)]
fn attach_ordered_slice<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    context: RelationalContext<'a, S>,
    params: &'a [SQLParam],
    ctes: &CteScope<S>,
    runtime: QueryRuntimeView<'a>,
    evaluator: SharedExpressionEvaluator<'a>,
    recheck_source: Option<crate::query::recheck_source::LockRowsRecheckInput<'_, S>>,
    presorted: bool,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    use crate::{ExternalSort, Limit};
    OperatorBuild::build(operator, |operator| {
        // DISTINCT executes before slicing. Its internal execution statement keeps the semantic flag so ORDER BY values are projected exactly once, but clears the count; only a statement that still has that count attaches the tie boundary here.
        let with_ties = statement.with_ties && statement.limit.is_some();
        let offset = resolve_limit_offset_with_ctes(
            statement.offset.as_ref(),
            context,
            params,
            "OFFSET",
            ctes,
        )?;
        let limit = if with_ties {
            Some(resolve_fetch_limit_with_ties(
                statement.limit.as_ref(),
                context,
                params,
                ctes,
            )?)
        } else {
            resolve_limit_offset_with_ctes(
                statement.limit.as_ref(),
                context,
                params,
                "LIMIT",
                ctes,
            )?
        };
        let mut tie_keys = None;
        if !statement.order_by.is_empty() {
            let resources = context.expressions.production_resources()?;
            let control = resources.control();
            let keys = resolved_order_keys(
                statement.order_by.iter().map(SortKeyRef::from),
                output_columns,
                Some(operator.row_schema()),
                evaluator.as_ref(),
                &control,
            )?;
            let keep = ordered_keep(limit, offset)?;
            let already_ordered = presorted || input_satisfies_ordering(&**operator, &keys);
            if !already_ordered {
                // A locking query must keep the complete sorted candidate stream: SKIP LOCKED skips rows, and a tuple-local recheck can drop a changed candidate, in which case PostgreSQL 18 surfaces the next candidate in sort order instead of returning fewer rows.
                let work_mem = physical_work_mem_bytes(runtime)?;
                operator.attach(|input| {
                    Ok(ExternalSort::new_with_control(
                        input,
                        keys.iter().copied(),
                        Arc::clone(&evaluator),
                        keep.filter(|_| statement.locking.is_empty() && !with_ties),
                        work_mem,
                        crate::relational::SortComparisonDomain::SqlOrdering,
                        &control,
                    )?)
                })?;
                if ctes.scans_backwards() {
                    operator.wrap(crate::prepare_backward_scan);
                }
            }
            if with_ties {
                tie_keys = Some((keys, resources));
            }
        }
        if !statement.locking.is_empty() {
            let max_rows = if with_ties {
                None
            } else {
                limit
                    .map(|limit| {
                        offset
                            .unwrap_or(0)
                            .checked_add(limit)
                            .ok_or_else(|| SQLError::TypeMismatch("OFFSET + LIMIT overflow".into()))
                    })
                    .transpose()?
            };
            operator.attach(|input| {
                super::attach_lock_rows(
                    context,
                    input,
                    statement,
                    params,
                    ctes,
                    max_rows,
                    recheck_source,
                )
            })?;
        }
        if with_ties {
            let (tie_keys, resources) = tie_keys.ok_or_else(|| {
                SQLError::Internal("FETCH ... WITH TIES has no ORDER BY keys".into())
            })?;
            operator.attach(|input| {
                Ok(Limit::with_ties_and_control(
                    input,
                    offset.unwrap_or(0),
                    limit.expect("WITH TIES row count resolved above"),
                    &tie_keys,
                    evaluator,
                    &resources.control(),
                )?)
            })?;
        } else if offset.is_some() || limit.is_some() {
            let resources = context.expressions.production_resources()?;
            operator.attach(|input| {
                Ok(Limit::new_with_control(
                    input,
                    offset.unwrap_or(0),
                    limit,
                    &resources.control(),
                )?)
            })?;
        }
        Ok(())
    })
}

fn input_satisfies_ordering(
    operator: &dyn crate::PhysicalOperator,
    keys: &[SortKeyRef<'_>],
) -> bool {
    let actual = operator.output_ordering();
    actual.len() >= keys.len()
        && actual.iter().zip(keys).all(|(actual, key)| {
            key.physical_order(operator.row_schema())
                .is_some_and(|required| actual.satisfies(&required))
        })
}

pub fn resolved_sort_keys(
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    hidden_schema: Option<&crate::RowSchema>,
    evaluator: &dyn crate::ExpressionEvaluator,
) -> Result<Vec<crate::SortKey>, SQLError> {
    let keys = resolved_order_keys(
        statement.order_by.iter().map(SortKeyRef::from),
        output_columns,
        hidden_schema,
        evaluator,
        &ProductionControl::uncontrolled(),
    )?;
    Ok(keys
        .iter()
        .map(|key| crate::SortKey {
            expr: key.expr.clone(),
            descending: key.descending,
            nulls_first: key.nulls_first,
        })
        .collect())
}

pub(super) fn resolved_order_keys<'a>(
    orders: impl IntoIterator<Item = SortKeyRef<'a>>,
    output_columns: &'a [OutputColumnMapping],
    hidden_schema: Option<&crate::RowSchema>,
    evaluator: &dyn crate::ExpressionEvaluator,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<SortKeyRef<'a>>>, SQLError> {
    let mut keys = ProductionVec::<SortKeyRef<'_>>::new(*control);
    'orders: for order in orders {
        control.check()?;
        let expr = resolve_order_expression_ref(order.expr, output_columns)?;
        if let Some(schema) = hidden_schema {
            if control.budget().is_some() {
                if let Some(ty) = evaluator.expression_type_with_control(expr, schema, control)? {
                    crate::require_ordering_operator(&ty)?;
                }
            } else if let Some(ty) = evaluator.expression_type(expr, schema)? {
                crate::require_ordering_operator(&ty)?;
            }
        }
        for existing in keys.iter() {
            if uqa_sql::semantics::aggregates::exprs_match_with_control(
                existing.expr,
                expr,
                control,
            )? {
                continue 'orders;
            }
        }
        keys.push_copy(SortKeyRef { expr, ..order })?;
    }
    Ok(keys.finish()?)
}

impl<'a> From<&'a uqa_sql::plan::OrderPlan> for SortKeyRef<'a> {
    fn from(order: &'a uqa_sql::plan::OrderPlan) -> Self {
        Self {
            expr: &order.expr,
            descending: order.descending,
            nulls_first: order
                .nulls
                .map(|nulls| matches!(nulls, uqa_sql::ast::NullsOrder::First)),
        }
    }
}

fn ordered_keep(limit: Option<u64>, offset: Option<u64>) -> Result<Option<usize>, SQLError> {
    limit
        .map(|limit| {
            let keep = offset
                .unwrap_or(0)
                .checked_add(limit)
                .ok_or_else(|| SQLError::TypeMismatch("OFFSET + LIMIT overflow".into()))?;
            usize::try_from(keep).map_err(|_| {
                SQLError::TypeMismatch(format!(
                    "OFFSET + LIMIT {keep} exceeds the platform row-count range"
                ))
            })
        })
        .transpose()
}
