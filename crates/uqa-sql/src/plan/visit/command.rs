//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow command expressions directly, including plans retained by utility commands.

use super::{try_visit_ctes, CommandPlan, QueryPlan, ScalarExpr};
use crate::plan::command_children::CommandInputs;

fn subqueries<'a, E>(
    values: impl IntoIterator<Item = &'a QueryPlan>,
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    for query in values {
        query.try_visit_scalar_expressions(visit)?;
    }
    Ok(())
}

impl crate::plan::ExpressionPlan {
    pub(crate) fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        visit(&self.scalar)?;
        subqueries(&self.subqueries, visit)
    }
}

impl CommandPlan {
    /// Visit scalar roots without copying the plan or collecting its children. Mutations retain their analysis order: CTEs, direct expressions, query inputs, then source inputs. Query-bearing utilities share the scalar rewrite's ownership boundary.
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
        match self.command_inputs() {
            CommandInputs::Mutation(command) => command.try_visit_dml_expressions(visit),
            CommandInputs::Plan(plan) => plan.try_visit_scalar_expressions(visit),
            CommandInputs::Arguments(params) => params
                .iter()
                .try_for_each(|plan| plan.try_visit_scalar_expressions(visit)),
            CommandInputs::None => Ok(()),
        }
    }

    fn try_visit_dml_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        try_visit_mutation_expressions(
            self.ctes(),
            self.expressions(),
            self.query_inputs(),
            self.source_input(),
            visit,
        )
    }
}

/// Visit a mutation's borrowed inputs in analysis order without rebuilding its command wrapper.
pub fn try_visit_mutation_expressions<'a, E>(
    ctes: &'a [super::CTEPlan],
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    queries: impl IntoIterator<Item = &'a QueryPlan>,
    source: Option<&'a super::SourcePlan>,
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    try_visit_ctes(ctes, visit)?;
    for expression in expressions {
        visit(expression)?;
    }
    subqueries(queries, visit)?;
    if let Some(source) = source {
        source.try_visit_scalar_expressions(visit)?;
    }
    Ok(())
}
