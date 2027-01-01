//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Automatic fusion for mixed text and vector retrieval predicates.

use super::{QueryPlan, RelationalPlan, ScalarExpr, SourcePlan};

pub(super) mod owned;
mod summary;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RetrievalSignalKind {
    Text,
    Vector,
}

/// Return whether optimization will introduce a mixed-modality fusion node under the source-aware qualifier policy.
pub fn query_contains_implicit_hybrid_fusion(query: &QueryPlan) -> bool {
    query.ctes.iter().any(cte_contains_implicit_hybrid_fusion)
        || relational_contains_implicit_hybrid_fusion(&query.root)
}

fn cte_contains_implicit_hybrid_fusion(cte: &crate::CTEPlan) -> bool {
    match &cte.body {
        crate::CTEPlanBody::Query(query) => query_contains_implicit_hybrid_fusion(query),
        crate::CTEPlanBody::Command(command) => match command.as_ref() {
            crate::CommandPlan::Insert(plan) => {
                plan.ctes.iter().any(cte_contains_implicit_hybrid_fusion)
                    || plan
                        .source
                        .as_deref()
                        .is_some_and(query_contains_implicit_hybrid_fusion)
                    || plan
                        .subqueries
                        .iter()
                        .any(query_contains_implicit_hybrid_fusion)
            }
            crate::CommandPlan::Update(plan) => {
                plan.ctes.iter().any(cte_contains_implicit_hybrid_fusion)
                    || plan
                        .source
                        .as_deref()
                        .is_some_and(source_contains_implicit_hybrid_fusion)
                    || plan
                        .subqueries
                        .iter()
                        .any(query_contains_implicit_hybrid_fusion)
            }
            crate::CommandPlan::Delete(plan) => {
                plan.ctes.iter().any(cte_contains_implicit_hybrid_fusion)
                    || plan
                        .source
                        .as_deref()
                        .is_some_and(source_contains_implicit_hybrid_fusion)
                    || plan
                        .subqueries
                        .iter()
                        .any(query_contains_implicit_hybrid_fusion)
            }
            crate::CommandPlan::Merge(plan) => {
                plan.ctes.iter().any(cte_contains_implicit_hybrid_fusion)
                    || source_contains_implicit_hybrid_fusion(&plan.source)
                    || plan
                        .subqueries
                        .iter()
                        .any(query_contains_implicit_hybrid_fusion)
            }
            _ => false,
        },
    }
}

fn relational_contains_implicit_hybrid_fusion(plan: &RelationalPlan) -> bool {
    match plan {
        RelationalPlan::QueryBlock(block) => {
            let allow_unqualified_signals = source_allows_unqualified_signals(block.from.as_ref());
            block.r#where.as_ref().is_some_and(|expression| {
                contains_implicit_hybrid_fusion(expression, allow_unqualified_signals)
            }) || block
                .from
                .as_ref()
                .is_some_and(source_contains_implicit_hybrid_fusion)
                || block
                    .subqueries
                    .iter()
                    .any(query_contains_implicit_hybrid_fusion)
        }
        RelationalPlan::SetOp {
            left,
            right,
            subqueries,
            ..
        } => {
            query_contains_implicit_hybrid_fusion(left)
                || query_contains_implicit_hybrid_fusion(right)
                || subqueries.iter().any(query_contains_implicit_hybrid_fusion)
        }
        RelationalPlan::Values { subqueries, .. } => {
            subqueries.iter().any(query_contains_implicit_hybrid_fusion)
        }
    }
}

fn source_contains_implicit_hybrid_fusion(source: &SourcePlan) -> bool {
    match source {
        SourcePlan::RetainedRows(_) => false,
        SourcePlan::Join { left, right, .. } => {
            source_contains_implicit_hybrid_fusion(left)
                || source_contains_implicit_hybrid_fusion(right)
        }
        SourcePlan::Subquery { body, .. } => query_contains_implicit_hybrid_fusion(body),
        SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. } => false,
    }
}

pub(super) fn source_allows_unqualified_signals(source: Option<&SourcePlan>) -> bool {
    source.is_some_and(|source| !matches!(source, SourcePlan::Join { .. }))
}

fn contains_implicit_hybrid_fusion(
    expression: &ScalarExpr,
    allow_unqualified_signals: bool,
) -> bool {
    match expression {
        ScalarExpr::And(parts) => {
            let mut signals = summary::Signals::default();
            signals.observe_conjunction(expression);
            signals.can_fuse(allow_unqualified_signals)
                || parts
                    .iter()
                    .any(|part| contains_implicit_hybrid_fusion(part, allow_unqualified_signals))
        }
        ScalarExpr::Or(parts) => parts
            .iter()
            .any(|part| contains_implicit_hybrid_fusion(part, allow_unqualified_signals)),
        _ => false,
    }
}

fn classify_signal(expression: &ScalarExpr) -> Option<(RetrievalSignalKind, Option<&str>)> {
    use uqa_sql::registry::FunctionKind;
    let ScalarExpr::Func {
        args,
        distinct,
        order_by,
        filter,
        ..
    } = expression
    else {
        return None;
    };
    if *distinct || !order_by.is_empty() || filter.is_some() {
        return None;
    }

    let kind = match uqa_sql::registry::operator_call(expression)? {
        FunctionKind::TextMatch | FunctionKind::BayesianMatch => RetrievalSignalKind::Text,
        FunctionKind::KNNMatch | FunctionKind::CalibratedVectorMatch => RetrievalSignalKind::Vector,
        _ => return None,
    };
    let qualifier = match args.first()? {
        ScalarExpr::Column(_)
        | ScalarExpr::Literal(_)
        | ScalarExpr::TypedLiteral { .. }
        | ScalarExpr::RetainedLiteral(_) => None,
        ScalarExpr::QualifiedColumn { qualifier, .. } => Some(qualifier.as_str()),
        _ => return None,
    };
    Some((kind, qualifier))
}

fn contains_explicit_fusion(expression: &ScalarExpr) -> bool {
    use uqa_sql::registry::FunctionKind;
    expression.any_node(|node| {
        matches!(
            uqa_sql::registry::operator_call(node),
            Some(
                FunctionKind::PositiveEvidencePool
                    | FunctionKind::FuseLogOdds
                    | FunctionKind::BayesianEvidenceFusion
                    | FunctionKind::AttentionFusion
                    | FunctionKind::LearnedFusion
            )
        )
    })
}
