//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL bit-string input, length constraints and output over Core's packed values.

use crate::error::{Result, SQLError};
pub const MAX_DECLARED_LENGTH: u32 = 83_886_080;

/// Fixed and varying declarations share a value representation, but have different input and assignment constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitStringKind {
    Fixed,
    Varying,
}

impl BitStringKind {
    /// Validate the one integer length supplied by the declaration owner. The caller owns modifier arity and array-shape validation.
    pub fn validate_length(self, length: i64) -> Result<u32> {
        let name = match self {
            Self::Fixed => "bit",
            Self::Varying => "varbit",
        };
        if length < 1 {
            return Err(error(
                "22023",
                format!("length for type {name} must be at least 1"),
            ));
        }
        if length > i64::from(MAX_DECLARED_LENGTH) {
            return Err(error(
                "22023",
                format!("length for type {name} cannot exceed {MAX_DECLARED_LENGTH}"),
            ));
        }
        Ok(length as u32)
    }

    pub fn check_length(self, length: u32, modifier: i32) -> Result<()> {
        if modifier <= 0 {
            return Ok(());
        }
        match self {
            Self::Fixed if length != modifier as u32 => Err(error(
                "22026",
                format!("bit string length {length} does not match type bit({modifier})"),
            )),
            Self::Varying if length > modifier as u32 => Err(error(
                "22001",
                format!("bit string too long for type bit varying({modifier})"),
            )),
            _ => Ok(()),
        }
    }
}

pub fn error(sqlstate: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message,
    }
}

use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    BitStringValue,
};
/// `PostgreSQL`'s largest admitted bit-string payload length, independent of a declared column modifier.
pub const MAX_BIT_LENGTH: u32 = i32::MAX as u32 - 7;
/// Copy network-order packed input, discarding unused low padding bits as `PostgreSQL`'s binary input does. The span contains exactly the bytes needed for the logical length.
pub fn from_packed_with_control(
    input: &[u8],
    length: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<BitStringValue>> {
    control.check()?;
    if length > MAX_BIT_LENGTH || input.len() != length.div_ceil(8) as usize {
        return Err(error(
            "22P03",
            "invalid length in external bit string".into(),
        ));
    }
    let mut bytes = ProductionVec::new(*control);
    bytes.reserve(input.len())?;
    bytes.extend_from_slice(input)?;
    clear_padding(bytes.as_mut_slice(), length);
    finish_bits(bytes, length, control)
}
pub fn clear_padding(bytes: &mut [u8], length: u32) {
    if let Some(last) = bytes.last_mut().filter(|_| !length.is_multiple_of(8)) {
        *last &= u8::MAX << (8 - length % 8);
    }
}

pub fn finish_bits(
    bytes: ProductionVec<'_, u8>,
    length: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<BitStringValue>> {
    BitStringValue::try_from_packed_with_control(bytes.finish()?, length, control)?
        .ok_or_else(|| SQLError::Internal("invalid constructed bit-string padding".into()))
}
