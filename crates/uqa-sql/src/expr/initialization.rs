//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Visit executable expression branches in initialization order. Unreachable arms still participate in result typing.

use crate::{
    ast::{BinaryOp, ConditionalExpression},
    SQLError, ScalarExpr,
};
use uqa_core::{memory::ProductionControl, Value};

pub fn visit(
    expression: &ScalarExpr,
    visitor: &mut impl FnMut(&ScalarExpr) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    visit_with_control(expression, visitor, &ProductionControl::uncontrolled())
}

/// Visit only executable branches with the original production allowance and both cancellation scopes. Literal CASE comparisons use the same controlled value operations as scalar evaluation.
pub fn visit_with_control(
    expression: &ScalarExpr,
    visitor: &mut impl FnMut(&ScalarExpr) -> Result<(), SQLError>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    visit_inputs_with_control(
        expression,
        &mut |part| visitor(part).map(|()| true),
        control,
    )
}

/// A bound operation may consume just one relation field. Returning false omits the operation's unevaluated input expressions.
pub fn visit_inputs_with_control(
    expression: &ScalarExpr,
    visitor: &mut impl FnMut(&ScalarExpr) -> Result<bool, SQLError>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    expression.try_visit(&mut |part| {
        control.check()?;
        let descend = visitor(part)?;
        control.check()?;
        if !descend {
            return Ok(false);
        }
        match part {
            ScalarExpr::Case {
                base,
                when,
                else_branch,
            } => {
                if let Some(base) = base {
                    visit_inputs_with_control(base, visitor, control)?;
                }
                for (condition, result) in when {
                    visit_inputs_with_control(condition, visitor, control)?;
                    let matched = match base.as_deref() {
                        Some(base) => literal_case_match(base, condition, control)?,
                        None => match literal(condition) {
                            Some(Value::Bool(value)) => Some(*value),
                            Some(Value::Null) => Some(false),
                            _ => None,
                        },
                    };
                    if matched != Some(false) {
                        visit_inputs_with_control(result, visitor, control)?;
                    }
                    if matched == Some(true) {
                        return Ok(false);
                    }
                }
                if let Some(otherwise) = else_branch {
                    visit_inputs_with_control(otherwise, visitor, control)?;
                }
                Ok(false)
            }
            ScalarExpr::Func {
                name,
                binding,
                args,
                ..
            } if ConditionalExpression::for_call(name, binding.as_ref())
                == Some(ConditionalExpression::Coalesce) =>
            {
                for arg in args {
                    visit_inputs_with_control(arg, visitor, control)?;
                    if literal(arg).is_some_and(|value| !matches!(value, Value::Null)) {
                        break;
                    }
                }
                Ok(false)
            }
            _ => Ok(true),
        }
    })
}

fn literal(expression: &ScalarExpr) -> Option<&Value> {
    match expression {
        ScalarExpr::Literal(value) | ScalarExpr::TypedLiteral { value, .. } => Some(value),
        _ => None,
    }
}

fn literal_case_match(
    base: &ScalarExpr,
    condition: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>, SQLError> {
    let (Some(left), Some(right)) = (literal(base), literal(condition)) else {
        return Ok(None);
    };
    case_literal_values_match((base, left), (condition, right), control)
}

/// Decide a simple CASE arm from literal values already produced by the caller. A comparison that needs the transaction's collation catalog stays available for execution.
pub fn case_literal_values_match(
    (base, left): (&ScalarExpr, &Value),
    (arm, right): (&ScalarExpr, &Value),
    control: &ProductionControl<'_>,
) -> Result<Option<bool>, SQLError> {
    use crate::catalog::collations::{derivation::Derivation, CollationSelection};
    use crate::schema::{ColumnTypeSchema, ScalarTypeSchema};
    control.check()?;
    if matches!((left, right), (Value::Null, _) | (_, Value::Null)) {
        return Ok(Some(false));
    }
    let columns = ColumnTypeSchema::new(&[]);
    let derivation = |expr: &ScalarExpr| match expr {
        ScalarExpr::Collated { collation, .. } => collation.derivation(),
        _ => columns
            .input_collation(expr)
            .map_or(Derivation::None, |oid| Derivation::Implicit(i64::from(oid))),
    };
    let selected = derivation(base).case_comparison(derivation(arm))?;
    if selected.is_some_and(|selection| {
        selection == CollationSelection::INDETERMINATE || selection.requires_catalog()
    }) {
        return Ok(None);
    }
    let op = BinaryOp::Equal.with_input_collation(selected);
    Ok(Some(
        crate::expr::eval_value_comparison_truth_with_engine(op, left, right, control, None, None)?
            == Some(true),
    ))
}

#[cfg(test)]
mod tests;
