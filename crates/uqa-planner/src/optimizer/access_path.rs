//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retrieval classification, predicate priority, and access-path choice.

use super::{AccessPathPlan, BinaryOp, QueryBlockPlan, ScalarExpr, SourcePlan};

pub(super) mod owned;

/// Put posting-list-compatible conjuncts before row residuals. The executor
/// can then build the smallest candidate set before touching documents.
pub(super) fn choose_access_path(block: &QueryBlockPlan) -> AccessPathPlan {
    if !matches!(block.from, Some(SourcePlan::Table { .. })) {
        return AccessPathPlan::Row;
    }
    let Some(predicate) = block.r#where.as_ref() else {
        return AccessPathPlan::Row;
    };
    // A typed catalog equality can only select its declared family. It does
    // not implement a generic storage filter inside a Boolean combination.
    if operator_compatible(predicate)
        || uqa_sql::catalog::index::operator_classes::HashSupport::bound_comparison(predicate)
            .is_some()
    {
        let score_limit_pushdown = block.limit.is_some()
            && !block.with_ties
            && root_score_retrieval(predicate)
            && !block.order_by.is_empty()
            && block.order_by.iter().all(|order| {
                order.descending
                    && matches!(
                        &order.expr,
                        ScalarExpr::Column(name)
                            | ScalarExpr::QualifiedColumn { column: name, .. }
                            if name == uqa_sql::semantics::SCORE_COLUMN
                    )
            });
        AccessPathPlan::OperatorTree {
            score_limit_pushdown,
        }
    } else if contains_retrieval(predicate) {
        AccessPathPlan::Hybrid
    } else {
        AccessPathPlan::Row
    }
}

fn root_score_retrieval(expression: &ScalarExpr) -> bool {
    use uqa_sql::registry::FunctionKind;
    matches!(
        uqa_sql::registry::operator_call(expression),
        Some(
            FunctionKind::TextMatch
                | FunctionKind::BayesianMatch
                | FunctionKind::FTSMatch
                | FunctionKind::BayesianMatchWithPrior
        )
    )
}

pub use uqa_sql::semantics::contains_retrieval;

fn operator_compatible(expression: &ScalarExpr) -> bool {
    if let Some(operand) = uqa_sql::semantics::parameter_membership_operand(expression) {
        return scalar_operand(operand);
    }
    if let Some(membership) = uqa_sql::semantics::membership_operands(expression) {
        return scalar_operand(membership.value)
            && membership.items.iter().all(|item| match item {
                uqa_sql::semantics::MembershipItem::Expression(expression) => {
                    scalar_operand(expression)
                }
                uqa_sql::semantics::MembershipItem::Constant(_) => true,
            });
    }
    match expression {
        ScalarExpr::And(items) | ScalarExpr::Or(items) => {
            !items.is_empty() && items.iter().all(operator_compatible)
        }
        ScalarExpr::Not(inner) => operator_compatible(inner),
        ScalarExpr::Binary { op, lhs, rhs } => {
            matches!(
                op,
                BinaryOp::Equal
                    | BinaryOp::NotEqual
                    | BinaryOp::Less
                    | BinaryOp::LessEqual
                    | BinaryOp::Greater
                    | BinaryOp::GreaterEqual
            ) && scalar_operand(lhs)
                && scalar_operand(rhs)
        }
        ScalarExpr::IsNull { expr, .. } => scalar_operand(expr),
        ScalarExpr::Between { expr, low, high } => {
            scalar_operand(expr) && scalar_operand(low) && scalar_operand(high)
        }
        ScalarExpr::Func { .. } => uqa_sql::registry::operator_call(expression)
            .is_some_and(uqa_sql::registry::FunctionKind::is_retrieval),
        _ => false,
    }
}

/// An operand a posting-list predicate can compare. A pseudo column the engine attaches to each row, such as `_doc_id`, and the `_meta` namespace filter a stored field only where the relation declares a column of that name, which the plan does not know, so a predicate on one stays a row filter.
fn scalar_operand(expression: &ScalarExpr) -> bool {
    match expression {
        ScalarExpr::Column(column) => !uqa_sql::semantics::is_engine_pseudo_column(column),
        ScalarExpr::QualifiedColumn { qualifier, column } => {
            qualifier != uqa_sql::semantics::META_QUALIFIER
                && !uqa_sql::semantics::is_engine_pseudo_column(column)
        }
        _ => uqa_sql::semantics::mutation_inputs::expr_is_row_independent(expression),
    }
}

pub use uqa_sql::semantics::retrieval_function;
