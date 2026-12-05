//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The bit-string overloads operate on the packed bytes and preserve the left operand's logical length.

use super::{
    clear_padding, error, finish_bits, BitStringValue, Produced, ProductionControl, ProductionVec,
    Result,
};
use crate::{ast::NumericOperator, SQLError};
use uqa_core::Value;

pub(in crate::expr) fn evaluate(
    operator: NumericOperator,
    arguments: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use NumericOperator::{BitAnd, BitNot, BitOr, BitXor, ShiftLeft, ShiftRight};
    control.check()?;
    let bits = match (operator, arguments) {
        (BitNot, [Value::BitString(left)]) => map_bytes(left, control, |_, byte| !byte)?,
        (BitAnd | BitOr | BitXor, [Value::BitString(left), Value::BitString(right)]) => {
            if left.bit_len() != right.bit_len() {
                let name = match operator {
                    BitAnd => "AND",
                    BitOr => "OR",
                    _ => "XOR",
                };
                return Err(error(
                    "22026",
                    format!("cannot {name} bit strings of different sizes"),
                ));
            }
            map_bytes(left, control, |index, byte| match operator {
                BitAnd => byte & right.as_bytes()[index],
                BitOr => byte | right.as_bytes()[index],
                _ => byte ^ right.as_bytes()[index],
            })?
        }
        (ShiftLeft | ShiftRight, [Value::BitString(left), Value::Int(count)]) => {
            // The selected right operand is an int4. Widening it before reversing a shift also handles INT_MIN.
            let offset = if operator == ShiftLeft {
                *count
            } else {
                -*count
            };
            let start = offset.div_euclid(8);
            let remainder = offset.rem_euclid(8) as u32;
            let bytes = left.as_bytes();
            let read = |index: i64| {
                usize::try_from(index)
                    .ok()
                    .and_then(|i| bytes.get(i))
                    .copied()
                    .unwrap_or(0)
            };
            map_bytes(left, control, |index, _| {
                let from = start + index as i64;
                let pair = u16::from_be_bytes([read(from), read(from + 1)]);
                (pair >> (8 - remainder)) as u8
            })?
        }
        _ => {
            return Err(SQLError::Internal(
                "invalid operands for selected bit-string operator".into(),
            ))
        }
    };
    let (bits, memory) = bits.into_parts();
    Ok(control.finish(Value::BitString(bits), memory)?)
}

fn map_bytes(
    input: &BitStringValue,
    control: &ProductionControl<'_>,
    mut transform: impl FnMut(usize, u8) -> u8,
) -> Result<Produced<BitStringValue>> {
    let mut bytes = ProductionVec::new(*control);
    bytes.reserve(input.as_bytes().len())?;
    for (index, byte) in input.as_bytes().iter().copied().enumerate() {
        bytes.push_copy(transform(index, byte))?;
    }
    clear_padding(bytes.as_mut_slice(), input.bit_len());
    finish_bits(bytes, input.bit_len(), control)
}
