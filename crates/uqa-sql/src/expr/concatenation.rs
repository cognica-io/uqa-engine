//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected concatenation keeps native carrier operations and catalog-aware scalar output separate.

use super::{EvalContext, Result, SQLError};
use crate::ast::FunctionBinding;
use crate::catalog::operators::OperandType;
use crate::type_resolution::concatenation;
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

pub(super) fn evaluate(
    binding: &FunctionBinding,
    oid: Option<u32>,
    arguments: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let [left, right] = arguments else {
        return Err(SQLError::Internal("invalid concatenation operands".into()));
    };
    let mixed = match oid {
        Some(oid) => {
            let operator = concatenation::selected(oid)
                .filter(|operator| {
                    matches!(
                        operator.result,
                        OperandType::Text | OperandType::Bytea | OperandType::JsonB
                    )
                })
                .ok_or_else(|| {
                    SQLError::Internal("invalid scalar concatenation identity".into())
                })?;
            concatenation::text_conversion(operator)
        }
        None => None,
    };
    if let Some(position) = mixed {
        let [left_type, right_type] = binding.argument_types.as_slice() else {
            return Err(SQLError::Internal(
                "concatenation lost its selected input types".into(),
            ));
        };
        if matches!(left, Value::Null) || matches!(right, Value::Null) {
            return Ok(control.finish(Value::Null, control.empty_reservation())?);
        }
        let text = super::cast_value_with_type_resolution_with_control(
            &arguments[position],
            Some([left_type, right_type][position]),
            "text",
            context.engine,
            control,
        )?;
        let Value::Str(converted) = &*text else {
            return Err(SQLError::Internal(
                "concatenation input did not produce text".into(),
            ));
        };
        let Value::Str(other) = &arguments[1 - position] else {
            return Err(SQLError::Internal(
                "concatenation text operand has an invalid carrier".into(),
            ));
        };
        let (left, right) = if position == 0 {
            (converted, other)
        } else {
            (other, converted)
        };
        return super::scalar_core::concatenate_text(left, right, control);
    }
    super::scalar_core::eval_core_functions_with_control("concat_op", arguments, control)
        .expect("existing concatenation kernel")
}

#[cfg(test)]
mod tests;
