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
            Some(dispatch) if dispatch.comparison_operands() => self.coerce_operator_operands(call),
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
            _ => Ok(call),
        }
    }

    pub(in super::super) fn coerce_operator_operands(
        &self,
        mut call: OwnedBindingCall,
    ) -> Result<OwnedBindingCall, SQLError> {
        let control = &self.context.control;
        let Some(selection) = self
            .context
            .comparison_operands(call.binding(), call.arguments())?
        else {
            return Ok(call);
        };
        call = call.map_argument(0, control, |argument| {
            self.operand_cast(argument, &selection.types[0])
        })?;
        if call.arguments().len() == 2 {
            call = call.map_argument(1, control, |argument| {
                self.operand_cast(argument, &selection.types[1])
            })?;
        }
        if let Some(target) = selection.array_target {
            call = call.map_argument(1, control, |argument| self.common_cast(argument, &target))?;
        }
        if let Some(binding) = selection.binding {
            call = call.replace_binding(Some(binding), control)?;
        }
        Ok(call)
    }
}
