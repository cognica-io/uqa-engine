//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Signed integer and unsigned identifier text input.

use crate::lexical::is_c_space;

/// Why text cannot be read as the requested integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegerInputError {
    /// The text writes an integer outside the type's range.
    OutOfRange,
    /// The text does not write an integer.
    InvalidSyntax,
}

/// Read `text` as `PostgreSQL`'s `pg_strtoint64_safe` does: surrounding whitespace, an optional sign, and decimal digits or `0x`, `0o` and `0b` digits, which single underscores may separate.
pub(crate) fn parse_int8(text: &str) -> Result<i64, IntegerInputError> {
    let bytes = text.as_bytes();
    let mut position = 0;
    while bytes.get(position).copied().is_some_and(is_c_space) {
        position += 1;
    }
    let negative = match bytes.get(position) {
        Some(b'-') => {
            position += 1;
            true
        }
        Some(b'+') => {
            position += 1;
            false
        }
        _ => false,
    };
    let (radix, prefixed): (u32, bool) = match (bytes.get(position), bytes.get(position + 1)) {
        (Some(b'0'), Some(b'x' | b'X')) => (16, true),
        (Some(b'0'), Some(b'o' | b'O')) => (8, true),
        (Some(b'0'), Some(b'b' | b'B')) => (2, true),
        _ => (10, false),
    };
    if prefixed {
        position += 2;
    }
    let first_digit = position;
    // The magnitude of `i64::MIN` divided by the radix bounds a value that one more digit keeps in range.
    let limit = i64::MIN.unsigned_abs() / u64::from(radix);
    let mut magnitude: u64 = 0;
    while let Some(&byte) = bytes.get(position) {
        if let Some(digit) = char::from(byte).to_digit(radix) {
            if magnitude > limit {
                return Err(IntegerInputError::OutOfRange);
            }
            magnitude = magnitude * u64::from(radix) + u64::from(digit);
            position += 1;
        } else if byte == b'_' {
            // A decimal integer may not begin with an underscore, and every underscore separates two digits.
            if !prefixed && position == first_digit {
                return Err(IntegerInputError::InvalidSyntax);
            }
            position += 1;
            if !bytes
                .get(position)
                .is_some_and(|next| char::from(*next).is_digit(radix))
            {
                return Err(IntegerInputError::InvalidSyntax);
            }
        } else {
            break;
        }
    }
    if position == first_digit {
        return Err(IntegerInputError::InvalidSyntax);
    }
    while bytes.get(position).copied().is_some_and(is_c_space) {
        position += 1;
    }
    if position != bytes.len() {
        return Err(IntegerInputError::InvalidSyntax);
    }
    if negative {
        if magnitude > i64::MIN.unsigned_abs() {
            return Err(IntegerInputError::OutOfRange);
        }
        Ok(0_i64.wrapping_sub_unsigned(magnitude))
    } else {
        i64::try_from(magnitude).map_err(|_| IntegerInputError::OutOfRange)
    }
}

/// Read an unsigned identifier as `PostgreSQL`'s `uint32in_subr` does. Conversion overflow precedes trailing syntax, which precedes narrowing to the declared width.
pub(crate) fn parse_uint32(text: &str) -> Result<u32, IntegerInputError> {
    let (value, tail) = parse_unsigned_prefix(text, UnsignedBase::Automatic)?;
    if tail.len() == text.len() || !tail.bytes().all(is_c_space) {
        return Err(IntegerInputError::InvalidSyntax);
    }
    narrow_uint32(value)
}

/// Base selection of the unsigned C conversion used by catalog identifiers.
#[derive(Clone, Copy)]
pub(super) enum UnsignedBase {
    Automatic,
    Decimal,
}

/// Read the same prefix as `strtoul`. An empty conversion leaves the original input, including any whitespace, at the end pointer.
pub(super) fn parse_unsigned_prefix(
    text: &str,
    base: UnsignedBase,
) -> Result<(u64, &str), IntegerInputError> {
    let input = text.trim_start_matches(is_c_space);
    let (negative, unsigned) = match input.as_bytes().first() {
        Some(b'-') => (true, &input[1..]),
        Some(b'+') => (false, &input[1..]),
        _ => (false, input),
    };
    let (radix, digits) = match (base, unsigned.as_bytes()) {
        (UnsignedBase::Automatic, [b'0', b'x' | b'X', first, ..]) if first.is_ascii_hexdigit() => {
            (16, &unsigned[2..])
        }
        (UnsignedBase::Automatic, [b'0', ..]) => (8, unsigned),
        _ => (10, unsigned),
    };
    let count = digits
        .bytes()
        .take_while(|&byte| char::from(byte).is_digit(radix))
        .count();
    if count == 0 {
        return Ok((0, text));
    }
    let magnitude =
        u64::from_str_radix(&digits[..count], radix).map_err(|_| IntegerInputError::OutOfRange)?;
    Ok((
        if negative {
            magnitude.wrapping_neg()
        } else {
            magnitude
        },
        &digits[count..],
    ))
}

/// Accept an unsigned or sign-extended 32-bit value from the platform-width unsigned conversion.
pub(super) fn narrow_uint32(value: u64) -> Result<u32, IntegerInputError> {
    let narrowed = value as u32;
    if u64::from(narrowed) == value || i64::from(narrowed.cast_signed()).cast_unsigned() == value {
        Ok(narrowed)
    } else {
        Err(IntegerInputError::OutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_int8, IntegerInputError};

    #[test]
    fn reads_every_form_postgresql_accepts() {
        for (text, value) in [
            ("42", 42),
            ("  -42\n", -42),
            ("+7", 7),
            ("1_000_000", 1_000_000),
            ("0x1F", 31),
            ("0X_1f", 31),
            ("-0o17", -15),
            ("0b1010", 10),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
            ("-0x8000000000000000", i64::MIN),
        ] {
            assert_eq!(parse_int8(text), Ok(value), "{text}");
        }
    }

    #[test]
    fn distinguishes_an_out_of_range_integer_from_other_text() {
        for text in [
            "9223372036854775808",
            "-9223372036854775809",
            "0x8000000000000000",
            "99999999999999999999",
        ] {
            assert_eq!(
                parse_int8(text),
                Err(IntegerInputError::OutOfRange),
                "{text}"
            );
        }
        for text in [
            "", " ", "-", "1.5", "1e3", "_1", "1_", "1__0", "0x", "0x_", "12a", "0b2", "--1",
        ] {
            assert_eq!(
                parse_int8(text),
                Err(IntegerInputError::InvalidSyntax),
                "{text}"
            );
        }
    }
}
