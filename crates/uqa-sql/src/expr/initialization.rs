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
                    let matched = match (base.as_deref(), literal(condition)) {
                        (None, Some(Value::Bool(value))) => Some(*value),
                        (None, Some(Value::Null)) => Some(false),
                        (Some(base), Some(condition)) => literal(base)
                            .map(|base| {
                                crate::expr::eval_binary_values_with_control(
                                    BinaryOp::Equal,
                                    base,
                                    condition,
                                    control,
                                )
                            })
                            .transpose()?
                            .map(|value| matches!(*value, Value::Bool(true))),
                        _ => None,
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

#[cfg(test)]
mod tests;
