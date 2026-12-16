//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected comparison signatures wrap independently owned operands in SQL evaluation order.

use super::{FunctionDispatch, OwnedBinder, OwnedBindingCall, SQLError};
use crate::ast::BinaryOp;

impl OwnedBinder<'_> {
    pub(in super::super) fn coerce_comparison_call(
        &self,
        call: OwnedBindingCall,
    ) -> Result<OwnedBindingCall, SQLError> {
        let Some(binding) = call.binding().filter(|binding| binding.builtin) else {
            return Ok(call);
        };
        match binding.dispatch {
            Some(FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct) => {
                self.coerce_argument_pair(call)
            }
            Some(FunctionDispatch::BetweenSymmetric) => {
                let [value, low, high] = call.arguments() else {
                    return Ok(call);
                };
                let low = self
                    .context
                    .semantic(self.context.binary_operand_types(
                        BinaryOp::GreaterEqual,
                        value,
                        low,
                    ))?
                    .flatten();
                let high = self
                    .context
                    .semantic(
                        self.context
                            .binary_operand_types(BinaryOp::LessEqual, value, high),
                    )?
                    .flatten();
                let expression = self.coerce_between(call.into_expression(), low, high)?;
                OwnedBindingCall::new(expression, &self.context.control)
            }
            Some(FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator) => {
                self.coerce_quantified_comparison(call)
            }
            Some(FunctionDispatch::Conditional(crate::ast::ConditionalExpression::NullIf)) => {
                self.coerce_argument_pair(call)
            }
            _ => Ok(call),
        }
    }

    fn coerce_argument_pair(
        &self,
        mut call: OwnedBindingCall,
    ) -> Result<OwnedBindingCall, SQLError> {
        let [left, right] = call.arguments() else {
            return Ok(call);
        };
        let types = self
            .context
            .semantic(
                self.context
                    .binary_operand_types(BinaryOp::Equal, left, right),
            )?
            .flatten();
        if let Some(types) = types {
            for index in 0..2 {
                call = call.map_argument(index, &self.context.control, |argument| {
                    self.operand_cast(argument, &types[index])
                })?;
            }
        }
        Ok(call)
    }

    pub(in super::super) fn coerce_quantified_comparison(
        &self,
        mut call: OwnedBindingCall,
    ) -> Result<OwnedBindingCall, SQLError> {
        let control = &self.context.control;
        let Some(selection) = self
            .context
            .quantified_operands(call.binding(), call.arguments())?
        else {
            return Ok(call);
        };
        call = call.map_argument(0, control, |argument| {
            self.operand_cast(argument, &selection.types[0])
        })?;
        if let Some(target) = selection.array_target {
            call = call.map_argument(1, control, |argument| self.common_cast(argument, &target))?;
        }
        if let Some(binding) = selection.binding {
            call = call.replace_binding(Some(binding), control)?;
        }
        Ok(call)
    }
}
