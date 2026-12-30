//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! In-place scalar rewrites follow stored definition order. Pending work borrows disjoint original fields.

use super::{
    query_visit::PlanMut, AssignmentPlan, CTEPlan, CTEPlanBody, CommandPlan, ConflictPlan,
    ExpressionPlan, MergeWhenPlan, OrderPlan, ProjectionPlan, QueryPlan, RelationalPlan,
    ScalarExpr, SourcePlan, UnifiedPlan, ViewCheckPlan,
};
use crate::{
    ast::{AssignmentTarget, WindowDefinition},
    construction::OrdinaryStack,
    ir::ScalarWindowSpec,
    semantics::view_rewrite::DeferredOuterRewrite,
};

mod commands;

enum Field<'a, D> {
    Plan(PlanMut<'a>),
    Source(&'a mut SourcePlan),
    CTEs(&'a mut [CTEPlan]),
    Queries(&'a mut [QueryPlan]),
    Parameters(&'a mut [ExpressionPlan]),
    Deferred(&'a mut [DeferredOuterRewrite]),
    Replacements(D),
    Scalar(&'a mut ScalarExpr),
    Scalars(&'a mut [ScalarExpr]),
    Rows(&'a mut [Vec<ScalarExpr>]),
    Projections(&'a mut [ProjectionPlan]),
    Orders(&'a mut [OrderPlan]),
    Windows(&'a mut [WindowDefinition<ScalarWindowSpec>]),
    Assignments(&'a mut [AssignmentPlan]),
    Targets(&'a mut [AssignmentTarget<ScalarExpr>]),
    Conflict(&'a mut ConflictPlan),
    Clauses(&'a mut [MergeWhenPlan]),
    Checks(&'a mut [ViewCheckPlan]),
}

struct Fields<'a, D> {
    pending: OrdinaryStack<Field<'a, D>, 4>,
}

impl<'a, D> Fields<'a, D> {
    fn slice<T>(&mut self, values: &'a mut [T], field: impl FnOnce(&'a mut [T]) -> Field<'a, D>) {
        if !values.is_empty() {
            self.pending.push(field(values));
        }
    }

    fn optional(&mut self, value: Option<&'a mut ScalarExpr>) {
        if let Some(value) = value {
            self.pending.push(Field::Scalar(value));
        }
    }

    /// Later clauses are scheduled first so the next field is visited in definition order.
    fn query(&mut self, query: &'a mut QueryPlan) {
        match &mut query.root {
            RelationalPlan::QueryBlock(block) => {
                self.slice(&mut block.subqueries, Field::Queries);
                self.slice(&mut block.windows, Field::Windows);
                self.slice(&mut block.distinct_on, Field::Scalars);
                self.optional(block.offset.as_mut());
                self.optional(block.limit.as_mut());
                self.slice(&mut block.order_by, Field::Orders);
                self.optional(block.having.as_mut());
                self.slice(&mut block.grouping_sets, Field::Rows);
                self.slice(&mut block.group_by, Field::Scalars);
                self.slice(&mut block.projections, Field::Projections);
                self.optional(block.r#where.as_mut());
                if let Some(source) = &mut block.from {
                    self.pending.push(Field::Source(source));
                }
                self.slice(&mut block.deferred_outer_rewrites, Field::Deferred);
            }
            RelationalPlan::SetOp {
                left,
                right,
                order_by,
                limit,
                offset,
                subqueries,
                ..
            } => {
                self.slice(subqueries, Field::Queries);
                self.optional(offset.as_deref_mut());
                self.optional(limit.as_deref_mut());
                self.slice(order_by, Field::Orders);
                self.pending.push(Field::Plan(PlanMut::Query(right)));
                self.pending.push(Field::Plan(PlanMut::Query(left)));
            }
            RelationalPlan::Values { rows, subqueries } => {
                self.slice(subqueries, Field::Queries);
                self.slice(rows, Field::Rows);
            }
        }
        self.slice(&mut query.ctes, Field::CTEs);
    }

    fn ctes(&mut self, ctes: &'a mut [CTEPlan]) {
        if let Some((cte, tail)) = ctes.split_first_mut() {
            self.slice(tail, Field::CTEs);
            if let Some(cycle) = &mut cte.cycle {
                self.pending.push(Field::Scalar(&mut cycle.mark_default));
                self.pending.push(Field::Scalar(&mut cycle.mark_value));
            }
            let plan = match &mut cte.body {
                CTEPlanBody::Query(query) => PlanMut::Query(query),
                CTEPlanBody::Command(command) => PlanMut::Command(command),
            };
            self.pending.push(Field::Plan(plan));
        }
    }

    fn expression(&mut self, value: &'a mut ExpressionPlan) {
        self.slice(&mut value.subqueries, Field::Queries);
        self.pending.push(Field::Scalar(&mut value.scalar));
    }

    fn source<E>(
        &mut self,
        source: &'a mut SourcePlan,
        visit: &mut dyn FnMut(&mut ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        match source {
            SourcePlan::Join {
                left, right, on, ..
            } => {
                self.optional(on.as_mut());
                self.pending.push(Field::Source(right));
                self.pending.push(Field::Source(left));
            }
            SourcePlan::Subquery { body, .. } => {
                self.pending.push(Field::Plan(PlanMut::Query(body)));
            }
            SourcePlan::Values { rows, .. } => self.slice(rows, Field::Rows),
            SourcePlan::Function { args, .. } => self.slice(args, Field::Scalars),
            SourcePlan::FunctionGroup { functions, .. } => {
                roots(
                    functions.iter_mut().flat_map(|function| &mut function.args),
                    visit,
                )?;
            }
            SourcePlan::RetainedRows(_) | SourcePlan::Table { .. } => (),
        }
        Ok(())
    }
}

fn roots<'a, E>(
    values: impl IntoIterator<Item = &'a mut ScalarExpr>,
    visit: &mut dyn FnMut(&mut ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    for value in values {
        value.try_visit_post_mut(visit)?;
    }
    Ok(())
}

fn walk<E>(
    plan: PlanMut<'_>,
    visit: &mut dyn FnMut(&mut ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    let mut fields = Fields {
        pending: OrdinaryStack::ordinary(),
    };
    fields.pending.push(Field::Plan(plan));
    while let Some(field) = fields.pending.pop() {
        match field {
            Field::Plan(PlanMut::Executable(plan)) => {
                fields.pending.push(Field::Plan(match plan {
                    UnifiedPlan::Query(query) => PlanMut::Query(query),
                    UnifiedPlan::Command(command) => PlanMut::Command(command),
                }));
            }
            Field::Plan(PlanMut::Query(query)) => fields.query(query),
            Field::Plan(PlanMut::Command(command)) => fields.command(command),
            Field::Source(source) => fields.source(source, visit)?,
            Field::CTEs(ctes) => fields.ctes(ctes),
            Field::Queries(queries) => {
                if let Some((first, tail)) = queries.split_first_mut() {
                    fields.slice(tail, Field::Queries);
                    fields.pending.push(Field::Plan(PlanMut::Query(first)));
                }
            }
            Field::Parameters(params) => {
                if let Some((first, tail)) = params.split_first_mut() {
                    fields.slice(tail, Field::Parameters);
                    fields.expression(first);
                }
            }
            Field::Deferred(rewrites) => {
                if let Some((first, tail)) = rewrites.split_first_mut() {
                    fields.slice(tail, Field::Deferred);
                    fields
                        .pending
                        .push(Field::Replacements(first.expressions_mut()));
                }
            }
            Field::Replacements(mut entries) => {
                if let Some(expression) = entries.next() {
                    fields.pending.push(Field::Replacements(entries));
                    fields.expression(expression);
                }
            }
            Field::Scalar(scalar) => scalar.try_visit_post_mut(visit)?,
            Field::Scalars(scalars) => roots(scalars, visit)?,
            Field::Rows(rows) => roots(rows.iter_mut().flatten(), visit)?,
            Field::Projections(items) => roots(
                items.iter_mut().map(|projection| &mut projection.expr),
                visit,
            )?,
            Field::Orders(orders) => roots(orders.iter_mut().map(|order| &mut order.expr), visit)?,
            Field::Windows(windows) => {
                roots(
                    windows
                        .iter_mut()
                        .flat_map(|window| window.spec.expressions_mut()),
                    visit,
                )?;
            }
            Field::Targets(targets) => {
                roots(
                    targets
                        .iter_mut()
                        .flat_map(AssignmentTarget::expressions_mut),
                    visit,
                )?;
            }
            Field::Conflict(conflict) => roots(conflict.expressions_mut(), visit)?,
            Field::Assignments(assignments) => {
                roots(
                    assignments
                        .iter_mut()
                        .flat_map(AssignmentPlan::expressions_mut),
                    visit,
                )?;
            }
            Field::Clauses(clauses) => {
                roots(
                    clauses.iter_mut().flat_map(MergeWhenPlan::expressions_mut),
                    visit,
                )?;
            }
            Field::Checks(checks) => {
                roots(checks.iter_mut().map(|check| &mut check.predicate), visit)?;
            }
        }
    }
    Ok(())
}

impl PlanMut<'_> {
    pub(super) fn rewrite(self, rewrite: &mut dyn FnMut(&mut ScalarExpr)) {
        let Ok(()) = walk(self, &mut |node| {
            rewrite(node);
            Ok::<_, std::convert::Infallible>(())
        });
    }
}

impl QueryPlan {
    /// Apply each edit at its original location and stop on the first error.
    pub(crate) fn try_rewrite_scalar_expressions<E>(
        &mut self,
        rewrite: &mut dyn FnMut(&mut ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        walk(PlanMut::Query(self), rewrite)
    }
}

impl UnifiedPlan {
    /// Apply each edit at its original location and stop on the first error.
    pub(crate) fn try_rewrite_scalar_expressions<E>(
        &mut self,
        rewrite: &mut dyn FnMut(&mut ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        walk(PlanMut::Executable(self), rewrite)
    }
}

/// Rewrite each scalar node after its original children.
pub fn rewrite_scalar_expression(
    expression: &mut ScalarExpr,
    rewrite: &mut dyn FnMut(&mut ScalarExpr),
) {
    let Ok(()) = expression.try_visit_post_mut(&mut |node| {
        rewrite(node);
        Ok::<_, std::convert::Infallible>(())
    });
}
