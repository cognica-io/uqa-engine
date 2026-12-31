//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered slicing and `FETCH ... WITH TIES` physical operators.

use super::ordering::resolve_order_expression_with_control;
use super::row_count::{resolve_fetch_limit_with_ties, resolve_limit_offset_with_ctes};
use super::RelationalContext;
use crate::physical::construction::OperatorBuild;
use crate::query::projection::physical_work_mem_bytes;
use crate::query::runtime::QueryRuntimeView;
use crate::query::{CTEScope, OutputColumnMapping};
use crate::relational::SortKeyRef;
use crate::SharedExpressionEvaluator;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{plan::QueryBlockPlan, SQLError, SQLParam};

#[cfg(test)]
mod tests;

/// Each execution stage borrows only the ordering, row count and row marks it consumes.
pub(super) struct OrderedSlice<'a> {
    pub(super) order: crate::query::ordering::OrderDeclarations<'a>,
    pub(super) replacements: &'a [Option<crate::ScalarExpr>],
    pub(super) count: Option<&'a QueryBlockPlan>,
    pub(super) locks: Option<&'a QueryBlockPlan>,
}

impl<'a> From<&'a QueryBlockPlan> for OrderedSlice<'a> {
    fn from(statement: &'a QueryBlockPlan) -> Self {
        Self {
            order: statement.into(),
            replacements: &[],
            count: Some(statement),
            locks: (!statement.locking.is_empty()).then_some(statement),
        }
    }
}

impl OrderedSlice<'_> {
    fn row_counts<S: Clone + 'static>(
        &self,
        context: RelationalContext<'_, S>,
        params: &[SQLParam],
        ctes: &CTEScope<S>,
    ) -> Result<(Option<u64>, Option<u64>, bool), SQLError> {
        // DISTINCT executes before slicing. Its internal execution statement keeps the semantic flag so ORDER BY values are projected exactly once, but clears the count; only a statement that still has that count attaches the tie boundary here.
        let count = self.count.and_then(|statement| statement.limit.as_ref());
        let with_ties = self.count.is_some_and(|statement| statement.with_ties) && count.is_some();
        let offset = resolve_limit_offset_with_ctes(
            self.count.and_then(|statement| statement.offset.as_ref()),
            context,
            params,
            "OFFSET",
            ctes,
        )?;
        let limit = if with_ties {
            Some(resolve_fetch_limit_with_ties(count, context, params, ctes)?)
        } else {
            resolve_limit_offset_with_ctes(count, context, params, "LIMIT", ctes)?
        };
        Ok((offset, limit, with_ties))
    }

    fn fixed_order<S: Clone + 'static>(
        &self,
        context: RelationalContext<'_, S>,
        params: &[SQLParam],
        ctes: &CTEScope<S>,
        control: ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        let Some(statement) = self.count else {
            return Ok(false);
        };
        crate::query::statement::directional_support::scan_order_is_fixed(
            context.catalog,
            statement,
            params,
            ctes,
            control,
        )
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = SortKeyRef<'_>> {
        self.order.terms.iter().enumerate().map(|(index, term)| {
            let mut key = SortKeyRef::from(term);
            key.expr = self
                .replacements
                .get(index)
                .and_then(Option::as_ref)
                .unwrap_or_else(|| self.order.expression(index, term));
            key
        })
    }
}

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
    ctes: &CTEScope<S>,
    runtime: QueryRuntimeView<'a>,
    evaluator: SharedExpressionEvaluator<'a>,
    recheck_source: Option<crate::query::recheck_source::LockRowsRecheckInput<'_, S>>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    attach_ordered_slice(
        operator,
        statement.into(),
        output_columns,
        super::ordering::FinalProjectionExecution {
            context,
            params,
            ctes,
            runtime,
            evaluator,
        },
        recheck_source,
        false,
    )
}

pub(super) fn attach_ordered_slice<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    selection: OrderedSlice<'_>,
    output_columns: &[OutputColumnMapping],
    execution: super::ordering::FinalProjectionExecution<'a, '_, S>,
    recheck_source: Option<crate::query::recheck_source::LockRowsRecheckInput<'_, S>>,
    presorted: bool,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    attach_projected_slice(
        operator,
        selection,
        output_columns,
        execution,
        recheck_source,
        presorted,
        |_| Ok(()),
    )
}

/// Evaluate targets independent of the sort on demand, including rows consumed by OFFSET.
pub(super) fn attach_projected_slice<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    selection: OrderedSlice<'_>,
    output_columns: &[OutputColumnMapping],
    execution: super::ordering::FinalProjectionExecution<'a, '_, S>,
    recheck_source: Option<crate::query::recheck_source::LockRowsRecheckInput<'_, S>>,
    presorted: bool,
    project: impl FnOnce(&mut OperatorBuild<'a>) -> Result<(), SQLError>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    use crate::{ExternalSort, Limit};
    let super::ordering::FinalProjectionExecution {
        context,
        params,
        ctes,
        runtime,
        evaluator,
    } = execution;
    OperatorBuild::build(operator, |operator| {
        let (offset, limit, with_ties) = selection.row_counts(context, params, ctes)?;
        let mut tie_keys = None;
        if !selection.order.terms.is_empty() {
            let resources = context.expressions.production_resources()?;
            let control = resources.control();
            let keys = resolved_order_keys(
                selection.keys(),
                output_columns,
                Some(operator.row_schema()),
                evaluator.as_ref(),
                &control,
            )?;
            let keep = ordered_keep(limit, offset)?;
            match crate::external_sort::SortInput::required(&**operator, &keys) {
                None => {}
                Some(_)
                    if presorted || selection.fixed_order(context, params, ctes, control)? => {}
                Some(order) => {
                    // A locking query must keep the complete sorted candidate stream: SKIP LOCKED skips rows, and a tuple-local recheck can drop a changed candidate, in which case PostgreSQL 18 surfaces the next candidate in sort order instead of returning fewer rows.
                    let work_mem = physical_work_mem_bytes(runtime)?;
                    operator.attach(|input| {
                        let sort = ExternalSort::new_with_control(
                            input,
                            keys.iter().copied(),
                            Arc::clone(&evaluator),
                            keep.filter(|_| selection.locks.is_none() && !with_ties),
                            work_mem,
                            order,
                            &control,
                        )?;
                        Ok(sort)
                    })?;
                    if ctes.scans_backwards() {
                        operator.wrap(crate::prepare_backward_scan);
                    }
                }
            }
            if with_ties {
                tie_keys = Some((keys, resources));
            }
        }
        project(operator)?;
        if let Some(statement) = selection.locks {
            let max_rows = if with_ties {
                None
            } else {
                requested_rows(limit, offset)?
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
        let expr = resolve_order_expression_with_control(order.expr, output_columns, control)?;
        if let Some(schema) = hidden_schema {
            let require_order = |ty: &uqa_sql::ColumnType| {
                uqa_sql::type_resolution::require_ordering_operator_with_catalog(
                    ty,
                    order.descending,
                    evaluator.enum_labels(),
                    control,
                )
            };
            if control.budget().is_some() {
                if let Some(ty) = evaluator.expression_type_with_control(expr, schema, control)? {
                    require_order(&ty)?;
                }
            } else if let Some(ty) = evaluator.expression_type(expr, schema)? {
                require_order(&ty)?;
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

fn requested_rows(limit: Option<u64>, offset: Option<u64>) -> Result<Option<u64>, SQLError> {
    limit
        .map(|count| {
            offset
                .unwrap_or(0)
                .checked_add(count)
                .ok_or_else(|| SQLError::TypeMismatch("OFFSET + LIMIT overflow".into()))
        })
        .transpose()
}

fn ordered_keep(limit: Option<u64>, offset: Option<u64>) -> Result<Option<usize>, SQLError> {
    requested_rows(limit, offset)?
        .map(|keep| {
            usize::try_from(keep).map_err(|_| {
                SQLError::TypeMismatch(format!(
                    "OFFSET + LIMIT {keep} exceeds the platform row-count range"
                ))
            })
        })
        .transpose()
}
