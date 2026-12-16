//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Network-order base-10000 numeric digits preserve scale and special signs.

use super::{size_error, Encoder, SQLError};
use uqa_core::DecimalValue;

const POSITIVE: u16 = 0;
const NEGATIVE: u16 = 0x4000;
const SIGN_MASK: u16 = 0xc000;
const NAN: u16 = SIGN_MASK;
const POSITIVE_INFINITY: u16 = 0xd000;
const NEGATIVE_INFINITY: u16 = 0xf000;
const GROUP_DIGITS: usize = 4;
const RADIX: u16 = 10_u16.pow(GROUP_DIGITS as u32);

impl Encoder<'_, '_> {
    pub(super) fn numeric(&mut self, value: &DecimalValue) -> Result<(), SQLError> {
        let special: Option<u16> = if value.is_nan() {
            Some(NAN)
        } else if value.is_positive_infinity() {
            Some(POSITIVE_INFINITY)
        } else if value.is_negative_infinity() {
            Some(NEGATIVE_INFINITY)
        } else {
            None
        };
        if let Some(sign) = special {
            self.write(&[0; 4])?;
            self.write(&sign.to_be_bytes())?;
            // PostgreSQL's compact infinity header exposes scale 32; NaN exposes zero.
            return self.write(&(if value.is_infinite() { 32_u16 } else { 0 }).to_be_bytes());
        }
        let text = value.to_sql_string_with_control(&self.control)?;
        let text = text.strip_prefix('-').unwrap_or(&text);
        let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
        let integer_groups = integer.len().div_ceil(GROUP_DIGITS);
        let groups = integer_groups + fraction.len().div_ceil(GROUP_DIGITS);
        let padding = integer_groups * GROUP_DIGITS - integer.len();
        let digit = |group: usize| -> u16 {
            let mut value = 0;
            for offset in 0..GROUP_DIGITS {
                let position = group * GROUP_DIGITS + offset;
                let byte = if position < padding {
                    b'0'
                } else if position - padding < integer.len() {
                    integer.as_bytes()[position - padding]
                } else {
                    fraction
                        .as_bytes()
                        .get(position - padding - integer.len())
                        .copied()
                        .unwrap_or(b'0')
                };
                value = value * 10 + u16::from(byte - b'0');
            }
            value
        };
        let mut first = 0;
        while first < groups && digit(first) == 0 {
            self.control.check()?;
            first += 1;
        }
        let mut end = groups;
        while end > first && digit(end - 1) == 0 {
            self.control.check()?;
            end -= 1;
        }
        let weight = if first == end {
            0
        } else {
            integer_groups as i64 - first as i64 - 1
        };
        self.write(
            &u16::try_from(end - first)
                .map_err(|_| size_error())?
                .to_be_bytes(),
        )?;
        self.write(
            &i16::try_from(weight)
                .map_err(|_| size_error())?
                .to_be_bytes(),
        )?;
        self.write(
            &(if value.is_negative() && first != end {
                NEGATIVE
            } else {
                POSITIVE
            })
            .to_be_bytes(),
        )?;
        self.write(
            &u16::try_from(fraction.len())
                .map_err(|_| size_error())?
                .to_be_bytes(),
        )?;
        for index in first..end {
            self.write(&digit(index).to_be_bytes())?;
        }
        Ok(())
    }
}

/// Expand the weighted base-10000 groups at the transmitted display scale.
/// The ordinary numeric input path applies the column's precision and scale.
pub(super) fn decode(
    data: &[u8],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<String>, SQLError> {
    use super::receive::{invalid, short};
    let (header, digits) = data.split_at_checked(8).ok_or_else(short)?;
    let count = usize::from(u16::from_be_bytes([header[0], header[1]]));
    let weight = i32::from(i16::from_be_bytes([header[2], header[3]]));
    let sign = u16::from_be_bytes([header[4], header[5]]);
    let scale = u16::from_be_bytes([header[6], header[7]]);
    if digits.len() != 2 * count || scale & SIGN_MASK != 0 {
        return Err(invalid("invalid length in external numeric value"));
    }
    for digit in digits.chunks_exact(2) {
        control.check()?;
        if u16::from_be_bytes([digit[0], digit[1]]) >= RADIX {
            return Err(invalid("invalid digit in external numeric value"));
        }
    }
    let mut text = uqa_core::memory::ProductionString::new(*control);
    match sign {
        POSITIVE => {}
        NEGATIVE => text.push('-')?,
        NAN => return Ok(control.copy_text("NaN")?),
        POSITIVE_INFINITY => return Ok(control.copy_text("Infinity")?),
        NEGATIVE_INFINITY => return Ok(control.copy_text("-Infinity")?),
        _ => return Err(invalid("invalid sign in external numeric value")),
    }
    let mut append = |pos: i32, width: usize| -> Result<(), SQLError> {
        control.check()?;
        let digit = usize::try_from(weight - pos)
            .ok()
            .and_then(|i| digits.get(2 * i..2 * i + 2))
            .map_or(0, |d| u16::from_be_bytes([d[0], d[1]]));
        if pos == -1 {
            text.push('.')?;
        }
        let mut divisor = RADIX;
        for _ in 0..width {
            divisor /= 10;
            text.push(char::from(b'0' + ((digit / divisor) % 10) as u8))?;
        }
        Ok(())
    };
    for pos in (0..=weight.max(0)).rev() {
        append(pos, GROUP_DIGITS)?;
    }
    for (index, offset) in (0..usize::from(scale)).step_by(GROUP_DIGITS).enumerate() {
        append(
            -1 - index as i32,
            (usize::from(scale) - offset).min(GROUP_DIGITS),
        )?;
    }
    Ok(text.finish()?)
}
