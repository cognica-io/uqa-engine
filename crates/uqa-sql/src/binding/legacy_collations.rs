//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Calls stored before each call recorded its input collation.
//!
//! A definition stored by an earlier release records no selection on its calls, which would then run under the database default collation. Loading derives the selection `PostgreSQL` records when it creates the definition for each view, CHECK constraint, default, rule and trigger condition these predicates find. Once derived, a call keeps its selection, so a later load finds nothing to derive.

use crate::{
    ast::{Expr, FunctionBinding, FunctionDispatch},
    plan::QueryPlan,
    ScalarExpr,
};

/// Whether a stored call reads its input collation but records no selection.
#[must_use]
pub fn call_lacks_input_collation(name: &str, binding: Option<&FunctionBinding>) -> bool {
    if let Some(binding) = binding {
        if binding.input_collation.is_some() {
            return false;
        }
        match binding.dispatch {
            Some(FunctionDispatch::Pattern { operator, .. }) => return reads_collation(operator),
            Some(FunctionDispatch::RegexSubstring | FunctionDispatch::SimilarSubstring) => {
                return true
            }
            Some(_) => return false,
            None => {}
        }
    } else if let Some((operator, _)) = super::legacy_patterns::marker(name, false) {
        return reads_collation(operator);
    }
    crate::catalog::builtin_routines::stored_input_collation(name, binding)
}

fn reads_collation(operator: crate::ast::PatternOperator) -> bool {
    operator.case_insensitive() || !operator.is_like()
}

/// Whether a stored expression has a call that [`call_lacks_input_collation`] finds.
#[must_use]
pub fn expression_lacks_input_collation(expression: &Expr) -> bool {
    expression.any_node(&|node| {
        matches!(node, Expr::Func { name, binding, .. } if call_lacks_input_collation(name, binding.as_ref()))
    })
}

/// Whether a stored query has a call that [`call_lacks_input_collation`] finds, including the calls of its subqueries.
#[must_use]
pub fn query_lacks_input_collation(query: &QueryPlan) -> bool {
    let mut lacking = false;
    query.visit_scalar_expressions(&mut |root| {
        root.visit(&mut |node| {
            if let ScalarExpr::Func { name, binding, .. } = node {
                lacking |= call_lacks_input_collation(name, binding.as_ref());
            }
        });
    });
    lacking
}

#[cfg(test)]
mod tests;
