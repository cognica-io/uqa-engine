//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL retrieval argument binding and lowering to runtime-independent expressions.

mod binding;
mod calls;
mod constants;
mod description;
mod fusion;
mod graph;
mod ir;
mod joins;
mod predicates;
#[cfg(test)]
mod tests;
use crate::semantics::graph_functions::{
    default_graph_name as default_operator_graph, GraphNameCatalog,
};
use crate::{ast::BinaryOp, SQLError, SQLParam, ScalarExpr};
pub use binding::{lower_sql_function_bound, lower_where_bound};
pub use description::{
    describe_vector_call, describe_vector_call_with_control, ProducedVectorCallDescription,
    VectorCallDescription,
};
pub use ir::{AttentionSpec, MultiStageEntry, RetrievalExpr, TextScoringMode};
pub use joins::lower_operator_join_table_function;
use std::collections::BTreeSet;
use uqa_core::{
    retrieval::{Direction as DeepGraphDirection, ExternalPriorMode, GatingSpec, MultiStageCutoff},
    Predicate, RangeEnd, Value,
};
type BindingResult<T> = Result<T, SQLError>;

/// Evaluates a scalar with the caller's parameter values and without runtime function hooks.
pub type ConstantEvaluator<'a> = dyn Fn(&ScalarExpr, &[SQLParam]) -> Result<Value, SQLError> + 'a;
/// A constant producer admits its constructed values under the original statement allowance.
pub type ControlledConstantEvaluator<'a> = dyn Fn(
        &ScalarExpr,
        &[SQLParam],
        &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError>
    + 'a;
pub struct RetrievalConstants<'a> {
    pub params: &'a [SQLParam],
    pub evaluate: &'a ConstantEvaluator<'a>,
    /// Whether the relation a predicate filters declares a column of the given name. A predicate on an engine pseudo column such as `_doc_id` filters a stored field only where the relation declares one; elsewhere it stays relational, where the column carries each row's value.
    pub stores: &'a dyn Fn(&str) -> bool,
}
impl RetrievalConstants<'_> {
    fn without_parameters(&self) -> RetrievalConstants<'_> {
        RetrievalConstants {
            params: &[],
            evaluate: self.evaluate,
            stores: self.stores,
        }
    }
}

/// Whether `expression` names an engine pseudo column, whose predicates lower according to the columns the relation declares.
#[must_use]
pub fn names_engine_pseudo_column(expression: &ScalarExpr) -> bool {
    let mut names = false;
    expression.visit(&mut |node| {
        if let ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. } = node {
            names |= crate::semantics::is_engine_pseudo_column(column);
        }
    });
    names
}
/// Runtime scalar evaluation and graph catalog access; SQL owns recursion and validation order.
pub trait RetrievalArguments: GraphNameCatalog {
    fn evaluate_argument(
        &self,
        expression: &ScalarExpr,
        params: &[SQLParam],
    ) -> Result<Value, SQLError>;
}

use calls::{
    bind_operator_argument, checked_retrieval_call_tree_present, lower_bayesian_match_with_prior,
    lower_calibrated_vector_match, lower_multi_field_match, lower_operator_arg, lower_signal_arg,
    lower_staged_retrieval, try_lower_fts_match, try_lower_knn_match, try_lower_text_match,
    validate_checked_retrieval_call_tree, validate_operator_function_arity,
    validate_probability_signal_contract,
};
use constants::{
    const_bool, const_f64, const_f64_vector, const_gating, const_optional_string, const_string,
    const_temporal_bound, const_usize, const_value, named_arg_expr,
};
use fusion::{
    lower_bayesian_evidence_fusion, lower_learned_fusion, lower_positive_evidence_pool,
    try_lower_attention_fusion,
};
use graph::lower_graph_function;
pub use predicates::parameterized_range_column;
use predicates::{column_name, lower_comparison, lower_document_boolean, lower_function};
pub use predicates::{conjuncts, Conjunct};

enum OptionalStringConstant {
    Null,
    Value(String),
}
impl OptionalStringConstant {
    fn into_option(self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Value(value) => Some(value),
        }
    }
}

/// Lower representable SQL predicates using the supplied constant evaluator. Unsupported scalar shapes remain relational predicates.
pub fn lower_where(expr: &ScalarExpr, constants: &RetrievalConstants<'_>) -> Option<RetrievalExpr> {
    if let Some(membership) =
        crate::semantics::membership_operands_with_params(expr, constants.params)
    {
        return lower_membership(
            membership.value,
            membership.items,
            membership.negated,
            constants,
        );
    }
    match expr {
        ScalarExpr::And(parts) => {
            let mut out: Vec<RetrievalExpr> = Vec::with_capacity(parts.len());
            for conjunct in predicates::conjuncts(parts, constants) {
                out.push(match conjunct {
                    Conjunct::Range(range) => range,
                    Conjunct::Part(part) => lower_where(part, constants)?,
                });
            }
            Some(predicates::conjunction(out, parts.len()))
        }
        ScalarExpr::Or(parts) => {
            let mut out: Vec<RetrievalExpr> = Vec::with_capacity(parts.len());
            for p in parts {
                out.push(lower_where(p, constants)?);
            }
            Some(lower_document_boolean(out, true))
        }
        // Complement is only sound when the inner predicate cannot be
        // NULL for any row (search functions, IS NULL tests). Column
        // comparisons under NOT fall through to the wildcard `None`
        // and keep three-valued semantics through the row-evaluator
        // relational evaluation: `NOT (col = 5)` must not match rows whose `col`
        // is NULL.
        ScalarExpr::Not(inner) if crate::semantics::expr_is_null_free(inner) => Some(
            RetrievalExpr::Complement(Box::new(lower_where(inner, constants)?)),
        ),
        ScalarExpr::Func { name, args, .. } if crate::registry::operator_call(expr).is_some() => {
            lower_function(name, args, constants)
        }
        ScalarExpr::Binary { op, lhs, rhs } => lower_comparison(*op, lhs, rhs, constants),
        ScalarExpr::IsNull { expr, negated } => {
            let field = predicates::filter_field(expr, constants)?;
            let predicate = if *negated {
                Predicate::IsNotNull
            } else {
                Predicate::IsNull
            };
            Some(RetrievalExpr::Filter {
                field,
                predicate,
                source: None,
            })
        }
        ScalarExpr::Between { expr, low, high } => {
            let field = predicates::filter_field(expr, constants)?;
            let lo = predicates::filter_constant(low, constants)?;
            let hi = predicates::filter_constant(high, constants)?;
            Some(predicates::strict_filter(
                field,
                Predicate::Between { low: lo, high: hi },
            ))
        }
        _ => None,
    }
}

fn lower_membership(
    expr: &ScalarExpr,
    list: crate::semantics::MembershipItems<'_>,
    negated: bool,
    constants: &RetrievalConstants<'_>,
) -> Option<RetrievalExpr> {
    let field = predicates::filter_field(expr, constants)?;
    let mut set: BTreeSet<Value> = BTreeSet::new();
    let mut has_null = false;
    for item in list.iter() {
        let value = match item {
            crate::semantics::MembershipItem::Expression(expression) => {
                const_value(expression, constants)?
            }
            crate::semantics::MembershipItem::Constant(value) => value.clone(),
        };
        // The untyped posting set has no selected element operator or session timezone. Keep these operands in the SQL evaluator; physical carrier identity is not their SQL equality.
        if matches!(value, Value::Array(_) | Value::Temporal(_)) {
            return None;
        }
        if matches!(value, Value::Null) {
            has_null = true;
            continue;
        }
        set.insert(value);
    }
    if negated {
        // `col NOT IN (...)`: a NULL in the list means no row
        // can ever satisfy it; otherwise complement the match
        // set but keep NULL rows excluded (three-valued NOT).
        if has_null {
            return Some(RetrievalExpr::Empty);
        }
        let filter = RetrievalExpr::Filter {
            field: field.clone(),
            predicate: Predicate::InSet(set),
            source: None,
        };
        let not_null = RetrievalExpr::Filter {
            field,
            predicate: Predicate::IsNotNull,
            source: None,
        };
        return Some(RetrievalExpr::Intersect(vec![
            RetrievalExpr::Complement(Box::new(filter)),
            not_null,
        ]));
    }
    Some(RetrievalExpr::Filter {
        field,
        predicate: Predicate::InSet(set),
        source: None,
    })
}
