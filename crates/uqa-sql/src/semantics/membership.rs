//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Membership operands shared by access selection, cardinality and key reads.

use crate::{
    ast::{ComparisonOperator, Quantifier},
    ir::ArrayComparison,
    ScalarExpr,
};
use uqa_core::Value;

/// An equality set or its SQL three-valued negation. The operands still require the consumer's ordinary safety and constant checks.
pub struct MembershipOperands<'a> {
    pub value: &'a ScalarExpr,
    pub items: MembershipItems<'a>,
    pub negated: bool,
}

/// Analyzed expressions or the borrowed resident values left after constant array folding.
#[derive(Clone, Copy)]
pub enum MembershipItems<'a> {
    Expressions(&'a [ScalarExpr]),
    Constants(&'a [Value]),
}

pub enum MembershipItem<'a> {
    Expression(&'a ScalarExpr),
    Constant(&'a Value),
}

impl<'a> MembershipItems<'a> {
    #[must_use]
    pub fn len(self) -> usize {
        match self {
            Self::Expressions(items) => items.len(),
            Self::Constants(items) => items.len(),
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn iter(self) -> impl Iterator<Item = MembershipItem<'a>> {
        let (expressions, constants): (&[ScalarExpr], &[Value]) = match self {
            Self::Expressions(items) => (items, &[]),
            Self::Constants(items) => (&[], items),
        };
        expressions
            .iter()
            .map(MembershipItem::Expression)
            .chain(constants.iter().map(MembershipItem::Constant))
    }
}

/// Borrow an IN list or its analyzed scalar-array comparison without dropping conversions. Empty ALL arrays stay scalar because they also accept a NULL left operand.
#[must_use]
pub fn membership_operands(expression: &ScalarExpr) -> Option<MembershipOperands<'_>> {
    membership_operands_with_params(expression, &[])
}

/// A generic plan can select membership access without retaining the keys of any invocation.
#[must_use]
pub fn parameter_membership_operand(expression: &ScalarExpr) -> Option<&ScalarExpr> {
    let comparison = native_membership(expression)?;
    matches!(comparison.array, ScalarExpr::Param(_)).then_some(comparison.operand)
}

fn native_membership(expression: &ScalarExpr) -> Option<ArrayComparison<'_>> {
    let ScalarExpr::Func {
        binding: Some(binding),
        args,
        ..
    } = expression
    else {
        return None;
    };
    let mut comparison = ArrayComparison::native(binding, args)?;
    if !matches!(
        (comparison.quantifier, comparison.operator),
        (Quantifier::Any, ComparisonOperator::Equal)
            | (Quantifier::All, ComparisonOperator::NotEqual)
    ) {
        return None;
    }
    // Folding can leave the array's result collation around a literal. The call owns equality. Keep casts and comparisons requiring a provider or a collation diagnostic in the evaluator.
    if binding.input_collation.is_some_and(|selection| {
        crate::catalog::collations::equality_key_collation(None, selection.oid()).is_some()
    }) {
        return None;
    }
    if let ScalarExpr::Collated { expr, .. } = comparison.array {
        comparison.array = expr;
    }
    Some(comparison)
}

/// Borrow a plain array parameter from this invocation. Deferred errors and NULL arrays remain scalar.
#[must_use]
pub fn membership_operands_with_params<'a>(
    expression: &'a ScalarExpr,
    params: &'a [crate::SQLParam],
) -> Option<MembershipOperands<'a>> {
    if let ScalarExpr::InList {
        expr,
        list,
        negated,
    } = expression
    {
        return Some(MembershipOperands {
            value: expr,
            items: MembershipItems::Expressions(list),
            negated: *negated,
        });
    }
    let comparison = native_membership(expression)?;
    let items = match comparison.array {
        ScalarExpr::Array(items) => MembershipItems::Expressions(items),
        expr => {
            let value = match expr {
                ScalarExpr::Literal(value) | ScalarExpr::TypedLiteral { value, .. } => value,
                ScalarExpr::RetainedLiteral(literal) => literal.value.resident_value()?,
                ScalarExpr::Param(number) => params.get(number.checked_sub(1)?)?.scalar_value()?,
                _ => return None,
            };
            let Value::Array(array) = value else {
                return None;
            };
            if array.dimensions().len() > 1 {
                return None;
            }
            MembershipItems::Constants(array.elements())
        }
    };
    let negated = comparison.quantifier == Quantifier::All;
    if negated && items.is_empty() {
        return None;
    }
    Some(MembershipOperands {
        value: comparison.operand,
        items,
        negated,
    })
}

#[cfg(test)]
mod tests;

/// Query-local columns participate in IN-list partitioning and window placement; an enclosing query's columns do not. A declared schema without physical scopes treats every column as local.
pub(crate) fn references_current_row(
    expression: &ScalarExpr,
    schema: Option<&crate::RowSchema>,
) -> bool {
    let mut found = false;
    expression.visit(&mut |node| {
        found |= node_references_current_row(node, schema);
    });
    found
}

pub(crate) fn node_references_current_row(
    node: &ScalarExpr,
    schema: Option<&crate::RowSchema>,
) -> bool {
    match node {
        ScalarExpr::Column(column) => {
            schema.is_none_or(|schema| schema.resolves_local_column(None, column))
        }
        ScalarExpr::QualifiedColumn { qualifier, column } => {
            schema.is_none_or(|schema| schema.resolves_local_column(Some(qualifier), column))
        }
        ScalarExpr::Position(position) => schema.is_none_or(|schema| {
            schema
                .slot(*position)
                .is_some_and(|slot| schema.slot_is_local(slot))
        }),
        ScalarExpr::InternalColumn(column) => schema.is_none_or(|schema| {
            schema
                .internal_slot(*column)
                .is_some_and(|slot| schema.slot_is_local(slot))
        }),
        ScalarExpr::QualifiedStar(qualifier) => schema.is_none_or(|schema| {
            schema
                .identities()
                .iter()
                .any(|identity| identity.qualifier() == Some(qualifier.as_str()))
        }),
        _ => false,
    }
}
