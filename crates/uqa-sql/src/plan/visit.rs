//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read-only traversal of every scalar expression a plan owns: the counterpart of the plan rewrite for analyses that check a plan without changing it.

use super::{
    CTEPlan, CTEPlanBody, CommandPlan, QueryPlan, RelationalPlan, SourcePlan, UnifiedPlan,
};
use crate::ir::ScalarExpr;

impl UnifiedPlan {
    /// Visit every scalar expression this plan owns, each root once, including those of its CTEs, relational sources, scalar subqueries and command inputs. The nested nodes of a root are reached through [`ScalarExpr::visit`].
    pub fn visit_scalar_expressions(&self, visit: &mut dyn FnMut(&ScalarExpr)) {
        let Ok(()) = self.try_visit_scalar_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Stop at the first callback error, without copying syntax or visiting later inputs.
    pub fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Query(query) => query.try_visit_scalar_expressions(visit)?,
            Self::Command(command) => command.try_visit_scalar_expressions(visit)?,
        }
        Ok(())
    }
}

impl<'a> super::PlanRef<'a> {
    pub fn visit_scalar_expressions(self, visit: &mut dyn FnMut(&ScalarExpr)) {
        let Ok(()) = self.try_visit_scalar_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Stop at the first callback error, without copying syntax or visiting later inputs.
    pub fn try_visit_scalar_expressions<E>(
        self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Query(query) => query.try_visit_scalar_expressions(visit)?,
            Self::Command(command) => command.try_visit_scalar_expressions(visit)?,
        }
        Ok(())
    }
}

fn try_visit_ctes<'a, E>(
    ctes: &'a [CTEPlan],
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    for cte in ctes {
        match &cte.body {
            CTEPlanBody::Query(query) => query.try_visit_scalar_expressions(visit)?,
            CTEPlanBody::Command(command) => command.try_visit_scalar_expressions(visit)?,
        }
        if let Some(cycle) = &cte.cycle {
            visit(&cycle.mark_value)?;
            visit(&cycle.mark_default)?;
        }
    }
    Ok(())
}

impl QueryPlan {
    /// Visit every scalar expression this query owns, each root once, including those of its CTEs, relational sources and scalar subqueries.
    pub fn visit_scalar_expressions(&self, visit: &mut dyn FnMut(&ScalarExpr)) {
        let Ok(()) = self.try_visit_scalar_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Stop at the first callback error, without copying syntax or visiting later inputs.
    pub fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        try_visit_ctes(&self.ctes, visit)?;
        self.root.try_visit_scalar_inputs(true, visit)
    }
}

impl RelationalPlan {
    /// Visit the scalar roots owned by this relational level. A caller that follows nested queries in their lexical scopes can visit those levels separately.
    pub(crate) fn try_visit_scalar_inputs<'a, E>(
        &'a self,
        descend_queries: bool,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        let subqueries = match self {
            RelationalPlan::QueryBlock(block) => {
                for rewrite in &block.deferred_outer_rewrites {
                    rewrite.try_visit_scalar_expressions(visit)?;
                }
                if let Some(source) = &block.from {
                    if descend_queries {
                        source.try_visit_scalar_expressions(visit)?;
                    } else {
                        source.try_visit_expressions::<E>(&mut |expression| {
                            visit(expression)?;
                            Ok(true)
                        })?;
                    }
                }
                for expression in block
                    .expression_steps(super::query::ExpressionOrder::Visit)
                    .flatten()
                {
                    visit(expression)?;
                }
                &block.subqueries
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
                if descend_queries {
                    left.try_visit_scalar_expressions(visit)?;
                    right.try_visit_scalar_expressions(visit)?;
                }
                for expression in order_by
                    .iter()
                    .map(|order| &order.expr)
                    .chain(limit.as_deref())
                    .chain(offset.as_deref())
                {
                    visit(expression)?;
                }
                subqueries
            }
            RelationalPlan::Values { rows, subqueries } => {
                for expression in rows.iter().flatten() {
                    visit(expression)?;
                }
                subqueries
            }
        };
        if descend_queries {
            for subquery in subqueries {
                subquery.try_visit_scalar_expressions(visit)?;
            }
        }
        Ok(())
    }
}

impl SourcePlan {
    /// Visit every scalar expression this source owns, each root once: join conditions, `VALUES` rows, function arguments and the expressions of the query bodies nested in derived tables.
    pub fn visit_scalar_expressions(&self, visit: &mut dyn FnMut(&ScalarExpr)) {
        let Ok(()) = self.try_visit_scalar_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Stop at the first callback error, without copying syntax or visiting later inputs.
    pub fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Self::Subquery { body, .. } = self {
            body.try_visit_scalar_expressions(visit)?;
        }
        let (children, expressions) = self.expression_inputs();
        for child in children.into_iter().flatten() {
            child.try_visit_scalar_expressions(visit)?;
        }
        for expression in expressions.flatten() {
            visit(expression)?;
        }
        Ok(())
    }
}

mod command;
pub use command::try_visit_mutation_expressions;
mod input;
pub(crate) use input::{
    visit_definition_scalar_roots, visit_scalar_nodes_with_work, visit_stored_definition_scalars,
};
