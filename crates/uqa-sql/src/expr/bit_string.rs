//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL bit-string input, length constraints and output over Core's packed values.

use crate::error::Result;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString, ProductionVec},
    BitStringValue,
};

mod integer;
pub(super) mod operators;
pub use integer::{from_integer_with_control, to_bigint, to_integer};

pub use uqa_sql_types::expr::bit_string::*;
/// Interpret binary or hexadecimal input. An input function checks the declared length before inspecting digits; explicit casts apply their modifier after unconstrained input instead.
pub fn input_with_control(
    text: &str,
    kind: BitStringKind,
    modifier: i32,
    control: &ProductionControl<'_>,
) -> Result<Produced<BitStringValue>> {
    control.check()?;
    let (digits, bits_per_digit) = match text.as_bytes().first() {
        Some(b'b' | b'B') => (&text[1..], 1),
        Some(b'x' | b'X') => (&text[1..], 4),
        _ => (text, 1),
    };
    let length = digits
        .len()
        .checked_mul(bits_per_digit)
        .and_then(|length| u32::try_from(length).ok())
        .filter(|length| *length <= MAX_BIT_LENGTH)
        .ok_or_else(|| {
            error(
                "54000",
                format!("bit string length exceeds the maximum allowed ({MAX_BIT_LENGTH})"),
            )
        })?;
    kind.check_length(length, modifier)?;
    let mut bytes = ProductionVec::new(*control);
    bytes.reserve(length.div_ceil(8) as usize)?;
    let digits_per_byte = 8 / bits_per_digit;
    for (index, chunk) in digits.as_bytes().chunks(digits_per_byte).enumerate() {
        control.check()?;
        let mut packed = 0_u8;
        for (position, digit) in chunk.iter().copied().enumerate() {
            let value = match digit {
                b'0'..=b'1' => digit - b'0',
                b'2'..=b'9' if bits_per_digit == 4 => digit - b'0',
                b'a'..=b'f' if bits_per_digit == 4 => digit - b'a' + 10,
                b'A'..=b'F' if bits_per_digit == 4 => digit - b'A' + 10,
                _ => {
                    let invalid = digits[index * digits_per_byte + position..]
                        .chars()
                        .next()
                        .expect("a digit byte exists");
                    let name = if bits_per_digit == 4 {
                        "hexadecimal"
                    } else {
                        "binary"
                    };
                    return Err(error(
                        "22P02",
                        format!("\"{invalid}\" is not a valid {name} digit"),
                    ));
                }
            };
            packed |= value << (8 - bits_per_digit * (position + 1));
        }
        bytes.push_copy(packed)?;
    }
    finish_bits(bytes, length, control)
}

/// Apply assignment or explicit-cast length semantics without changing the borrowed source or allocating an unpacked temporary.
pub fn coerce_with_control(
    value: &BitStringValue,
    kind: BitStringKind,
    modifier: i32,
    explicit: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<BitStringValue>> {
    control.check()?;
    if modifier <= 0 || (kind == BitStringKind::Fixed && modifier as u32 > MAX_BIT_LENGTH) {
        return Ok(value.clone_with_control(control)?);
    }
    if !explicit {
        kind.check_length(value.bit_len(), modifier)?;
    }
    let length = match kind {
        BitStringKind::Fixed => modifier as u32,
        BitStringKind::Varying => value.bit_len().min(modifier as u32),
    };
    if length == value.bit_len() {
        return Ok(value.clone_with_control(control)?);
    }
    let byte_length = length.div_ceil(8) as usize;
    let mut bytes = ProductionVec::new(*control);
    bytes.reserve(byte_length)?;
    for position in 0..byte_length {
        bytes.push_copy(value.as_bytes().get(position).copied().unwrap_or(0))?;
    }
    clear_padding(bytes.as_mut_slice(), length);
    finish_bits(bytes, length, control)
}

/// Emit exactly the logical bits, preserving leading zeroes and partial final bytes under the invoking output allowance.
pub fn output_with_control(
    value: &BitStringValue,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    control.check()?;
    let mut output = ProductionString::new(*control);
    output.reserve(value.bit_len() as usize)?;
    for (position, byte) in value.as_bytes().iter().copied().enumerate() {
        control.check()?;
        let count = (value.bit_len() as usize - position * 8).min(8);
        for bit in 0..count {
            output.push(if byte & (0x80 >> bit) == 0 { '0' } else { '1' })?;
        }
    }
    Ok(output.finish()?)
}

#[cfg(test)]
mod tests;
