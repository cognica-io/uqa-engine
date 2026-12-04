//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ICU encodes decimal runs in segments of at most 254 digits. The primary lead comes from the selected Unicode data.

use super::elements::{CollationElement, PENDING_CE_BUFFER_SIZE};
use uqa_core::{
    memory::{ProductionControl, ProductionSmallVec},
    ValueRetentionError,
};

pub(super) fn append(
    digits: &[u8],
    lead: u8,
    output: &mut ProductionSmallVec<'_, [CollationElement; PENDING_CE_BUFFER_SIZE]>,
    control: ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let lead = u32::from(lead) << 24;
    let mut remaining_digits = digits;
    while !remaining_digits.is_empty() {
        control.check()?;
        while let [0, _, ..] = remaining_digits {
            control.check()?;
            remaining_digits = &remaining_digits[1..];
        }
        let (segment, next) = remaining_digits.split_at(remaining_digits.len().min(254));
        remaining_digits = next;
        if let Some(primary) = compact(segment) {
            output.push(CollationElement::new_from_primary(lead | primary))?;
            continue;
        }
        let mut primary = lead
            | ((128
                + u32::try_from(segment.len())
                    .expect("254 digits")
                    .div_ceil(2))
                << 16);
        let mut length = segment.len();
        while length >= 2 && segment[length - 2..length] == [0, 0] {
            length -= 2;
        }
        let mut remaining = &segment[..length];
        let mut first = true;
        let mut shift = 8;
        while !remaining.is_empty() {
            let pair = if first && remaining.len() % 2 != 0 {
                let (&digit, tail) = remaining.split_first().expect("one digit");
                remaining = tail;
                u32::from(digit)
            } else {
                let (digits, tail) = remaining.split_at(2);
                remaining = tail;
                10 * u32::from(digits[0]) + u32::from(digits[1])
            };
            first = false;
            let byte = 11 + 2 * pair - u32::from(remaining.is_empty());
            primary |= byte << shift;
            if shift == 0 || remaining.is_empty() {
                output.push(CollationElement::new_from_primary(primary))?;
                primary = lead;
                shift = 16;
            } else {
                shift -= 8;
            }
        }
    }
    Ok(())
}

/// The shortest ICU primary encoding reserves 74 two-byte, 40 three-byte and 16 four-byte lead values.
fn compact(digits: &[u8]) -> Option<u32> {
    if digits.len() > 7 {
        return None;
    }
    let value = digits.iter().fold(0_u32, |n, d| n * 10 + u32::from(*d));
    if value < 74 {
        return Some((2 + value) << 16);
    }
    let value = value - 74;
    if value < 40 * 254 {
        return Some(((76 + value / 254) << 16) | ((2 + value % 254) << 8));
    }
    let value = value - 40 * 254;
    if value < 16 * 254 * 254 {
        return Some(
            ((116 + value / (254 * 254)) << 16)
                | ((2 + value / 254 % 254) << 8)
                | (2 + value % 254),
        );
    }
    None
}
