//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A model section orders keys by bytes. Encode the finite continued
//! fraction of a reduced rational. Term lengths precede decimal digits.
//! Each reciprocal reverses the order, as does a negative sign. A terminal
//! term sorts before a further positive fraction at the same depth.
//! The identity suffix follows the last marker and never affects value order.

use super::{components, integer, TypeError, TypeResult};
use uqa_core::memory::ProductionControl;

const NEGATIVE: u8 = 0;
const NONNEGATIVE: u8 = 1;
const END: u8 = 0;
const NEXT: u8 = 1;
const INVALID: TypeError = TypeError::Invalid("invalid rational index prefix");

pub(crate) fn encode(
    frame: &[u8],
    control: &ProductionControl<'_>,
    mut push: impl FnMut(u8) -> TypeResult<()>,
) -> TypeResult<()> {
    let (numerator, denominator) = components(frame)?;
    let n = integer(numerator, control)?;
    let mut reverse = n.is_negative();
    push(if reverse { NEGATIVE } else { NONNEGATIVE })?;
    let mut a = n.abs_with_control(control)?;
    let mut b = integer(denominator, control)?;
    loop {
        control.check()?;
        let remainder = a
            .checked_rem_with_control(&b, control)?
            .ok_or(TypeError::NumericOutOfRange)?;
        let exact = a
            .checked_sub_with_control(&remainder, control)?
            .ok_or(TypeError::NumericOutOfRange)?;
        let quotient = exact
            .checked_div_to_scale_with_control(&b, 0, control)?
            .ok_or(TypeError::NumericOutOfRange)?;
        let digits = quotient.to_canonical_string_with_control(control)?;
        let length = u32::try_from(digits.len()).map_err(|_| TypeError::NumericOutOfRange)?;
        let end = remainder.is_zero();
        let tag = if end { END } else { NEXT };
        for byte in length
            .to_be_bytes()
            .into_iter()
            .chain(digits.bytes())
            .chain([tag])
        {
            push(if reverse { !byte } else { byte })?;
        }
        if end {
            return Ok(());
        }
        (a, b) = (b, remainder);
        reverse = !reverse;
    }
}

pub(crate) fn validate(bytes: &[u8]) -> TypeResult<()> {
    let (&sign, mut bytes) = bytes.split_first().ok_or(INVALID)?;
    let mut reverse = match sign {
        NEGATIVE => true,
        NONNEGATIVE => false,
        _ => return Err(INVALID),
    };
    let mut first = true;
    loop {
        let decode = |byte: u8| if reverse { !byte } else { byte };
        let (len, body) = bytes
            .split_first_chunk::<{ size_of::<u32>() }>()
            .ok_or(INVALID)?;
        let len = usize::try_from(u32::from_be_bytes(len.map(decode))).map_err(|_| INVALID)?;
        let (digits, rest) = body.split_at_checked(len).ok_or(INVALID)?;
        let (&tag, rest) = rest.split_first().ok_or(INVALID)?;
        let leading = decode(*digits.first().ok_or(INVALID)?);
        if !digits.iter().all(|&c| decode(c).is_ascii_digit())
            || (leading == b'0' && (!first || len != 1))
        {
            return Err(INVALID);
        }
        match decode(tag) {
            END if rest.is_empty() => {
                // The canonical expansion never ends in a reciprocal of
                // one. Zero has a single nonnegative spelling.
                if (!first && len == 1 && leading == b'1') || (sign == NEGATIVE && leading == b'0')
                {
                    return Err(INVALID);
                }
                return Ok(());
            }
            NEXT => {
                first = false;
                reverse = !reverse;
                bytes = rest;
            }
            _ => return Err(INVALID),
        }
    }
}
