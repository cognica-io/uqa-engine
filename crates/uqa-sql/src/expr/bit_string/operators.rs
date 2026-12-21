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
            shifted(left, offset, left.bit_len(), control)?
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
    build_bytes(input.bit_len(), control, |index| {
        transform(index, input.as_bytes()[index])
    })
}

fn build_bytes(
    length: u32,
    control: &ProductionControl<'_>,
    mut byte: impl FnMut(usize) -> u8,
) -> Result<Produced<BitStringValue>> {
    let mut bytes = ProductionVec::new(*control);
    let count = length.div_ceil(u8::BITS) as usize;
    bytes.reserve(count)?;
    for index in 0..count {
        bytes.push_copy(byte(index))?;
    }
    clear_padding(bytes.as_mut_slice(), length);
    finish_bits(bytes, length, control)
}

/// Copy a packed window starting at a signed bit offset. Shifts retain the original
/// length and zero-fill outside the source. Substrings pass the clipped length.
pub(in crate::expr) fn shifted(
    input: &BitStringValue,
    offset: i64,
    length: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<BitStringValue>> {
    let start = offset.div_euclid(8);
    let remainder = offset.rem_euclid(8) as u32;
    let read = |index: i64| {
        usize::try_from(index)
            .ok()
            .and_then(|i| input.as_bytes().get(i))
            .copied()
            .unwrap_or(0)
    };
    build_bytes(length, control, |index| {
        let from = start + index as i64;
        let pair = u16::from_be_bytes([read(from), read(from + 1)]);
        (pair >> (8 - remainder)) as u8
    })
}

fn overlay_lengths(prefix: usize, replacement: usize, suffix: usize) -> Result<(usize, usize)> {
    let too_long = || {
        error(
            "54000",
            "bit string length exceeds the maximum allowed".into(),
        )
    };
    let tail = prefix.checked_add(replacement).ok_or_else(too_long)?;
    let total = tail
        .checked_add(suffix)
        .filter(|length| *length <= super::MAX_BIT_LENGTH as usize)
        .ok_or_else(too_long)?;
    Ok((tail, total))
}

/// Assemble a packed prefix, replacement and suffix without materializing
/// three intermediate bit strings. A negative count can overlap both slices.
pub(in crate::expr) fn overlay(
    source: &BitStringValue,
    replacement: &BitStringValue,
    first: usize,
    last: usize,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let length = source.bit_len() as usize;
    let prefix = first.min(length);
    let suffix = last.min(length);
    let (tail, total) = overlay_lengths(prefix, replacement.bit_len() as usize, length - suffix)?;
    let bits = build_bytes(total as u32, control, |byte| {
        let mut result = 0;
        for i in 0..u8::BITS as usize {
            let pos = byte * u8::BITS as usize + i;
            let bit = if pos < prefix {
                source.bit(pos as u32)
            } else if pos < tail {
                replacement.bit((pos - prefix) as u32)
            } else {
                source.bit((suffix + (pos - tail)) as u32)
            };
            result = (result << 1) | u8::from(bit.unwrap_or(false));
        }
        result
    })?;
    let (bits, memory) = bits.into_parts();
    Ok(control.finish(Value::BitString(bits), memory)?)
}

#[test]
fn overlay_lengths_reject_both_overflows_before_allocating() {
    let limit = super::MAX_BIT_LENGTH as usize;
    assert_eq!(
        overlay_lengths(1, limit - 2, 1).unwrap(),
        (limit - 1, limit)
    );
    for (prefix, replacement, suffix) in [
        (usize::MAX, 1, 0),
        (1, 1, usize::MAX),
        (limit, 0, 1),
        (limit, limit, limit),
    ] {
        assert_eq!(
            overlay_lengths(prefix, replacement, suffix)
                .unwrap_err()
                .sqlstate(),
            Some("54000")
        );
    }
}
