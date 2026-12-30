//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Boolean and comparison lowering for SQL predicates.

use super::{
    const_f64, const_value, lower_bayesian_evidence_fusion, lower_bayesian_match_with_prior,
    lower_calibrated_vector_match, lower_graph_function, lower_learned_fusion,
    lower_multi_field_match, lower_operator_arg, lower_positive_evidence_pool,
    lower_staged_retrieval, try_lower_attention_fusion, try_lower_fts_match, try_lower_knn_match,
    try_lower_text_match, BinaryOp, Predicate, RangeEnd, RetrievalConstants, RetrievalExpr,
    ScalarExpr, TextScoringMode, Value,
};
use crate::semantics::mutation_inputs::{expr_is_row_independent, top_level_column};

/// Build document-level SQL Boolean algebra without weakening the carrier
/// contract of the generic set operators. Homogeneous graph children keep
/// their `GraphPostingList` carrier and its explicit subgraph merge policy.
/// Only a heterogeneous SQL predicate inserts the lossless Phi codec at each
/// graph/document boundary.
pub(super) fn lower_document_boolean(
    mut children: Vec<RetrievalExpr>,
    union: bool,
) -> RetrievalExpr {
    let graph_children = children
        .iter()
        .filter(|child| tree_returns_graph(child))
        .count();
    if graph_children > 0 && graph_children < children.len() {
        children = children
            .into_iter()
            .map(|child| {
                if tree_returns_graph(&child) {
                    RetrievalExpr::EncodeGraphPosting {
                        source: Box::new(child),
                    }
                } else {
                    child
                }
            })
            .collect();
    }
    if union {
        RetrievalExpr::Union(children)
    } else {
        RetrievalExpr::Intersect(children)
    }
}

pub(super) fn tree_returns_graph(tree: &RetrievalExpr) -> bool {
    match tree {
        RetrievalExpr::Traverse { .. }
        | RetrievalExpr::RegularPathQuery { .. }
        | RetrievalExpr::PageRank { .. }
        | RetrievalExpr::HITS { .. }
        | RetrievalExpr::BetweennessCentrality { .. }
        | RetrievalExpr::TemporalTraverse { .. } => true,
        RetrievalExpr::Intersect(children) | RetrievalExpr::Union(children) => {
            !children.is_empty() && children.iter().all(tree_returns_graph)
        }
        RetrievalExpr::Composed(children) => children.last().is_some_and(tree_returns_graph),
        _ => false,
    }
}

pub(super) fn lower_function(
    name: &str,
    args: &[ScalarExpr],
    constants: &RetrievalConstants<'_>,
) -> Option<RetrievalExpr> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "text_match" => {
            try_lower_text_match("text_match", args, constants, TextScoringMode::BM25).ok()
        }
        "bayesian_match" => try_lower_text_match(
            "bayesian_match",
            args,
            constants,
            TextScoringMode::BayesianBM25,
        )
        .ok(),
        "fts_match" => try_lower_fts_match(args, constants).ok(),
        "bayesian_match_with_prior" => lower_bayesian_match_with_prior(args, constants),
        "calibrated_vector_match" => lower_calibrated_vector_match(args, constants),
        // Standalone knn_match preserves raw cosine similarities;
        // calibration to (0, 1) only fires inside fusion contexts.
        "knn_match" => try_lower_knn_match(args, constants).ok(),
        "fuse_bayesian_evidence" | "fuse_log_odds" => {
            lower_bayesian_evidence_fusion(args, constants)
        }
        "pool_positive_evidence" => lower_positive_evidence_pool(args, constants),
        "multi_field_match" => lower_multi_field_match(args, constants),
        "staged_retrieval" => lower_staged_retrieval(args, constants),
        "attention" | "fuse_attention" | "fuse_multihead" => {
            try_lower_attention_fusion(&lower, args, constants).ok()
        }
        "learned_fusion" | "fuse_learned" => lower_learned_fusion(args, constants),
        "sparse_threshold" => {
            if args.len() != 2 {
                return None;
            }
            let source = lower_operator_arg(args.first()?, constants)?;
            let threshold = const_f64(args.get(1)?, constants)?;
            Some(RetrievalExpr::SparseThreshold {
                source: Box::new(source),
                threshold,
            })
        }
        _ => lower_graph_function(&lower, args, constants),
    }
}

/// Identify the column and its other operand without copying either of them.
fn comparison_inputs<'a>(
    lhs: &'a ScalarExpr,
    rhs: &'a ScalarExpr,
) -> Option<(&'a ScalarExpr, &'a ScalarExpr, bool)> {
    match (top_level_column(lhs), top_level_column(rhs)) {
        (Some(_), _) => Some((lhs, rhs, false)),
        (None, Some(_)) => Some((rhs, lhs, true)),
        _ => None,
    }
}

/// In WHERE, a strict comparison with a NULL operand has no true rows.
/// Neither an index's total ordering nor its NULL bucket represents SQL UNKNOWN.
pub(super) fn strict_filter(field: String, predicate: Predicate) -> RetrievalExpr {
    if !predicate.all_targets(|value| !matches!(value, Value::Null)) {
        return RetrievalExpr::Empty;
    }
    RetrievalExpr::Filter {
        field,
        predicate,
        source: None,
    }
}

pub(super) fn lower_comparison(
    op: BinaryOp,
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    constants: &RetrievalConstants<'_>,
) -> Option<RetrievalExpr> {
    let (col_expr, val_expr, swap) = comparison_inputs(lhs, rhs)?;
    let field = filter_field(col_expr, constants)?;
    let value = filter_constant(val_expr, constants)?;
    let predicate = match (op, swap) {
        (BinaryOp::Equal, _) => Predicate::Equals(value),
        (BinaryOp::NotEqual, _) => Predicate::NotEquals(value),
        (BinaryOp::Less, false) | (BinaryOp::Greater, true) => Predicate::LessThan(value),
        (BinaryOp::LessEqual, false) | (BinaryOp::GreaterEqual, true) => {
            Predicate::LessThanOrEqual(value)
        }
        (BinaryOp::Greater, false) | (BinaryOp::Less, true) => Predicate::GreaterThan(value),
        (BinaryOp::GreaterEqual, false) | (BinaryOp::LessEqual, true) => {
            Predicate::GreaterThanOrEqual(value)
        }
        _ => return None,
    };
    Some(strict_filter(field, predicate))
}

/// What a conjunction holds once two bounds of one column have become one range.
pub enum Conjunct<'a> {
    /// A lower and an upper comparison of one column, at the place of the first of the two.
    Range(RetrievalExpr),
    /// A predicate that is lowered by itself.
    Part(&'a ScalarExpr),
}

/// One bound of a column: its comparison with another operand, read in either operand order.
struct ColumnBound<'a> {
    column: &'a ScalarExpr,
    operand: &'a ScalarExpr,
    lower: bool,
    inclusive: bool,
}

fn column_bound(part: &ScalarExpr) -> Option<ColumnBound<'_>> {
    let ScalarExpr::Binary { op, lhs, rhs } = part else {
        return None;
    };
    let (column, operand, swap) = comparison_inputs(lhs, rhs)?;
    let (lower, inclusive) = match (op, swap) {
        (BinaryOp::Greater, false) | (BinaryOp::Less, true) => (true, false),
        (BinaryOp::GreaterEqual, false) | (BinaryOp::LessEqual, true) => (true, true),
        (BinaryOp::Less, false) | (BinaryOp::Greater, true) => (false, false),
        (BinaryOp::LessEqual, false) | (BinaryOp::GreaterEqual, true) => (false, true),
        _ => return None,
    };
    Some(ColumnBound {
        column,
        operand,
        lower,
        inclusive,
    })
}

/// The field of a range whose endpoint is supplied by the caller. Resolution of
/// the actual endpoint, including NULL and coercions, belongs to predicate lowering.
pub(crate) fn parameterized_range_column(predicate: &ScalarExpr) -> Option<&ScalarExpr> {
    let bound = column_bound(predicate)?;
    (bound.operand.contains_parameter() && expr_is_row_independent(bound.operand))
        .then_some(bound.column)
}

fn range(
    low: &ColumnBound<'_>,
    high: &ColumnBound<'_>,
    constants: &RetrievalConstants<'_>,
) -> Option<RetrievalExpr> {
    let field = filter_field(low.column, constants)?;
    let end = |bound: &ColumnBound<'_>| {
        let value = filter_constant(bound.operand, constants)?;
        Some(if bound.inclusive {
            RangeEnd::Inclusive(value)
        } else {
            RangeEnd::Exclusive(value)
        })
    };
    let predicate = match (end(low)?, end(high)?) {
        (RangeEnd::Inclusive(low), RangeEnd::Inclusive(high)) => Predicate::Between { low, high },
        (low, high) => Predicate::Range { low, high },
    };
    Some(strict_filter(field, predicate))
}

/// Independent analyzed bounds on one unchanged column retain a single range access path, whichever of them are strict, in whichever operand order and whatever else the conjunction holds: a bound that stays a comparison of its own selects every row on its side of the column. Coerced or differently qualified columns keep their separate comparisons, and so does a further bound on a column whose range is formed.
pub fn conjuncts<'a>(
    parts: &'a [ScalarExpr],
    constants: &RetrievalConstants<'_>,
) -> Vec<Conjunct<'a>> {
    let bounds: Vec<Option<ColumnBound<'_>>> = parts.iter().map(column_bound).collect();
    let mut joined = vec![false; parts.len()];
    let mut conjuncts = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        if joined[index] {
            continue;
        }
        let formed = bounds[index].as_ref().and_then(|first| {
            bounds
                .iter()
                .enumerate()
                .skip(index + 1)
                .find_map(|(other, second)| {
                    let second = second.as_ref()?;
                    if joined[other] || second.lower == first.lower || second.column != first.column
                    {
                        return None;
                    }
                    let (low, high) = if first.lower {
                        (first, second)
                    } else {
                        (second, first)
                    };
                    Some((other, range(low, high, constants)?))
                })
        });
        conjuncts.push(match formed {
            Some((other, range)) => {
                joined[other] = true;
                Conjunct::Range(range)
            }
            None => Conjunct::Part(part),
        });
    }
    conjuncts
}

/// The lowered conjuncts as one expression. Two bounds that were the whole conjunction are their range itself, as an inclusive pair always was.
pub(super) fn conjunction(mut children: Vec<RetrievalExpr>, parts: usize) -> RetrievalExpr {
    if children.len() == 1 && parts > 1 {
        children.remove(0)
    } else {
        lower_document_boolean(children, false)
    }
}

/// A storage predicate has no declared operand type or invoking session, so it cannot replace a selected temporal SQL operator.
pub(super) fn filter_constant(
    expression: &ScalarExpr,
    constants: &RetrievalConstants<'_>,
) -> Option<Value> {
    let value = const_value(expression, constants)?;
    (!matches!(value, Value::Temporal(_))).then_some(value)
}

/// The stored field a predicate on `expr` filters. An engine pseudo column is one only where the relation declares a column of that name, and the `_meta` namespace never is: a predicate on either stays relational, where the column carries the row's value.
pub(super) fn filter_field(
    expr: &ScalarExpr,
    constants: &RetrievalConstants<'_>,
) -> Option<String> {
    match expr {
        ScalarExpr::QualifiedColumn { qualifier, .. }
            if qualifier == crate::semantics::META_QUALIFIER =>
        {
            None
        }
        _ => column_name(expr).filter(|column| {
            !crate::semantics::is_engine_pseudo_column(column) || (constants.stores)(column)
        }),
    }
}

pub(super) fn column_name(expr: &ScalarExpr) -> Option<String> {
    top_level_column(expr).map(str::to_owned)
}
