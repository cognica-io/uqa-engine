//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary operator operands take the argument types of their selected SQL operators before planning. An `unknown` literal or parameter is coerced to the type its operator declares, as `PostgreSQL` parse analysis coerces it, and numeric operands keep their selected coercions.

use super::{Binder, BindingCall, ColumnType, Produced, SQLError, ScalarExpr};
use crate::ast::{BinaryOp, FunctionDispatch};
use crate::type_resolution::common::base_type;
use uqa_core::Value;

pub(super) use crate::type_resolution::common::unknown_input;

impl Binder<'_, '_> {
    /// Coerce one operand to the argument type its selected operator declares. An `unknown` literal already carries text, so a text target needs no conversion.
    pub(super) fn operand_cast(
        &mut self,
        expression: &mut ScalarExpr,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        if matches!(expression, ScalarExpr::Literal(Value::Str(_)))
            && matches!(
                base_type(target),
                ColumnType::Text | ColumnType::Varchar(None)
            )
        {
            return Ok(());
        }
        self.common_cast(expression, target)
    }

    /// Bind both operands to the selected operator's argument types.
    pub(super) fn coerce_comparison(
        &mut self,
        types: Option<Produced<[ColumnType; 3]>>,
        lhs: &mut ScalarExpr,
        rhs: &mut ScalarExpr,
    ) -> Result<(), SQLError> {
        if let Some(types) = types {
            self.operand_cast(lhs, &types[0])?;
            self.operand_cast(rhs, &types[1])?;
        }
        Ok(())
    }

    /// `a BETWEEN b AND c` resolves `a >= b` and `a <= c` independently. The shared operand is cast only when both operators select the same type for it.
    pub(super) fn coerce_between(
        &mut self,
        types: [Option<Produced<[ColumnType; 3]>>; 2],
        value: &mut ScalarExpr,
        low: &mut ScalarExpr,
        high: &mut ScalarExpr,
    ) -> Result<(), SQLError> {
        let [low_types, high_types] = types;
        if let Some([_, low_type, _]) = low_types.as_deref() {
            self.operand_cast(low, low_type)?;
        }
        if let Some([_, high_type, _]) = high_types.as_deref() {
            self.operand_cast(high, high_type)?;
        }
        if let (Some(low_types), Some(high_types)) = (low_types, high_types) {
            if low_types[0] == high_types[0] {
                self.operand_cast(value, &low_types[0])?;
            }
        }
        Ok(())
    }

    /// Comparison syntax represented as a call: `IS DISTINCT FROM`, `BETWEEN SYMMETRIC`, `op ANY/ALL (array)` and `NULLIF`.
    pub(super) fn coerce_comparison_call(
        &mut self,
        call: &mut BindingCall,
    ) -> Result<(), SQLError> {
        let Some(binding) = call.binding.as_ref().filter(|binding| binding.builtin) else {
            return Ok(());
        };
        match binding.dispatch {
            Some(FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct) => {
                self.coerce_argument_pair(&mut call.arguments)
            }
            Some(FunctionDispatch::BetweenSymmetric) => {
                let [value, low, high] = call.arguments.as_mut_slice() else {
                    return Ok(());
                };
                let types = [
                    self.semantic(self.binary_operand_types(BinaryOp::GreaterEqual, value, low))?
                        .flatten(),
                    self.semantic(self.binary_operand_types(BinaryOp::LessEqual, value, high))?
                        .flatten(),
                ];
                self.coerce_between(types, value, low, high)
            }
            Some(FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator) => {
                self.coerce_quantified_comparison(&mut call.arguments)
            }
            Some(FunctionDispatch::Conditional(crate::ast::ConditionalExpression::NullIf)) => {
                self.coerce_argument_pair(&mut call.arguments)
            }
            _ => Ok(()),
        }
    }

    fn coerce_argument_pair(&mut self, arguments: &mut [ScalarExpr]) -> Result<(), SQLError> {
        let [left, right] = arguments else {
            return Ok(());
        };
        let types = self
            .semantic(self.binary_operand_types(BinaryOp::Equal, left, right))?
            .flatten();
        self.coerce_comparison(types, left, right)
    }

    /// `a op ANY (array)` resolves `op` against the array's element type, or against `unknown` when the array is an untyped literal, then casts the array to an array of the selected right operand type.
    pub(super) fn coerce_quantified_comparison(
        &mut self,
        arguments: &mut [ScalarExpr],
    ) -> Result<(), SQLError> {
        let [value, array, ScalarExpr::Literal(Value::Str(operator))] = arguments else {
            return Ok(());
        };
        let Some(op) = comparison_operator(operator) else {
            return Ok(());
        };
        let value_type = self.semantic(self.common_context(value))?.flatten();
        let array_type = self.semantic(self.common_context(array))?.flatten();
        let element_type = match array_type.as_deref().map(base_type) {
            None => None,
            Some(ty) if crate::type_resolution::array_element_type(ty).is_some() => {
                crate::type_resolution::array_element_type(ty)
                    .map(|element| element.clone_with_control(&self.context.control))
                    .transpose()?
            }
            Some(_) => return Ok(()),
        };
        let element = element_type
            .as_deref()
            .map(|element| element.clone_with_control(&self.context.control))
            .transpose()?;
        let Some(types) = self
            .semantic(self.operator_types(op, value, value_type, array, element_type))?
            .flatten()
        else {
            return Ok(());
        };
        self.operand_cast(value, &types[0])?;
        // Both a literal array and an ARRAY constructor retain the conversion to the selected operator's element type. The implicit cast marker keeps a whole-array conversion distinct from a written constructor cast.
        let relabel = element
            .as_deref()
            .is_some_and(|element| *element != types[1]);
        if array_type.is_none() || relabel {
            let array_target = ColumnType::array_with_control(
                types[1].clone_with_control(&self.context.control)?,
                &self.context.control,
            )?;
            self.common_cast(array, &array_target)?;
        }
        Ok(())
    }
}

pub(super) fn comparison_operator(operator: &str) -> Option<BinaryOp> {
    Some(match operator {
        "=" => BinaryOp::Equal,
        "<>" | "!=" => BinaryOp::NotEqual,
        "<" => BinaryOp::Less,
        "<=" => BinaryOp::LessEqual,
        ">" => BinaryOp::Greater,
        ">=" => BinaryOp::GreaterEqual,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
