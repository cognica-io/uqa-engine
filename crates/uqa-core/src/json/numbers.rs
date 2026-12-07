//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{JsonReadError, JsonReadWork};
use crate::memory::{Budgeted, Produced, ProductionControl, ProductionString};

/// Read a validated generic JSON number as the destination integer type. Its signedness determines whether a leading minus is admissible, including for zero.
pub fn parse_json_integer<T: std::str::FromStr<Err = std::num::ParseIntError>>(
    text: &str,
) -> Option<T> {
    // The longest primitive integer spelling is i128::MIN, including its sign.
    const MAX_BYTES: usize = i128::MIN.unsigned_abs().ilog10() as usize + 2;
    if text.len() > MAX_BYTES {
        return None;
    }
    text.parse().ok()
}

/// Native integers observed when Serde visits an arbitrary-precision JSON number directly from input.
pub enum IntegerToken {
    Unsigned(u64),
    Signed(i64),
}

impl IntegerToken {
    /// Classify a validated JSON numeric token. Signed zero retains its lexical sign in the arbitrary-precision representation.
    pub fn from_lexeme(bytes: &[u8]) -> Option<Self> {
        const MAX_BYTES: usize = u64::MAX.ilog10() as usize + 1;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        if let Ok(value) = text.parse::<u64>() {
            return Some(Self::Unsigned(value));
        }
        text.parse::<i64>()
            .ok()
            .filter(|value| value.is_negative())
            .map(Self::Signed)
    }

    pub fn deserialize<T: serde::de::DeserializeOwned>(self) -> serde_json::Result<T> {
        use serde::de::value::{I64Deserializer, U64Deserializer};
        match self {
            Self::Unsigned(value) => T::deserialize(U64Deserializer::new(value)),
            Self::Signed(value) => T::deserialize(I64Deserializer::new(value)),
        }
    }
}

/// Copy a validated number token using the public arbitrary-precision spelling. The mantissa stays lexical and the exponent has a lowercase marker and an explicit sign.
pub fn copy_json_number_with_control(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, JsonReadError> {
    super::work::inline(copy_number(text.as_bytes(), control, &mut ()))
}

/// Copy the same numeric spelling within the enclosing read's memory and work allowances.
pub async fn copy_json_number_with_work<W: JsonReadWork<Error = JsonReadError>>(
    text: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Budgeted<String>, JsonReadError> {
    Ok(copy_number(text, control, work)
        .await?
        .into_budgeted()
        .unwrap_or_else(|_| unreachable!("admitted JSON number")))
}

async fn copy_number<W: JsonReadWork<Error = JsonReadError>>(
    text: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Produced<String>, JsonReadError> {
    let mut output = ProductionString::new(*control);
    let mut offset = 0;
    for bytes in text.chunks(4096) {
        work.checkpoint().await?;
        let chunk = std::str::from_utf8(bytes).map_err(|_| JsonReadError::InvalidJson)?;
        if let Some(index) = chunk.find(['e', 'E']) {
            output.push_str(&chunk[..index])?;
            output.push('e')?;
            if !matches!(text.get(offset + index + 1), Some(b'+' | b'-')) {
                output.push('+')?;
            }
            output.push_str(&chunk[index + 1..])?;
        } else {
            output.push_str(chunk)?;
        }
        offset += bytes.len();
    }
    Ok(output.finish()?)
}
