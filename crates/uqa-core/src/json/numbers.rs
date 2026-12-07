//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{JsonReadError, JsonReadWork};
use crate::memory::{Budgeted, ProductionControl, ProductionString};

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

/// Copy a validated number token under its allocation and work owners. Arbitrary-precision JSON preserves the mantissa and normalizes the exponent marker and sign.
pub async fn copy_json_number_with_work<W: JsonReadWork<Error = JsonReadError>>(
    text: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<Budgeted<String>, JsonReadError> {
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
    Ok(output
        .finish()?
        .into_budgeted()
        .unwrap_or_else(|_| unreachable!("admitted JSON number")))
}
