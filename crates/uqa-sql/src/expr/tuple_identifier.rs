//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text input and the native `ItemPointerData` layout for the SQL `tid` type.

use super::integer_input::{narrow_uint32, parse_unsigned_prefix, UnsignedBase};
use crate::{catalog::operators::OperandType, SQLError};
use uqa_core::{
    memory::{ProductionControl, ProductionString},
    TupleIdentifier, TupleIdentifierBytes,
};

pub(super) fn input(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<TupleIdentifier, SQLError> {
    let mut start = 0;
    for chunk in text.as_bytes().chunks(ProductionString::CHUNK_BYTES) {
        control.check()?;
        if let Some(index) = chunk
            .iter()
            .position(|byte| matches!(byte, b'(' | b',' | b')'))
        {
            if chunk[index] != b')' {
                if let Some(value) = coordinates(&text[start + index + 1..]) {
                    return Ok(value);
                }
            }
            break;
        }
        start += chunk.len();
    }
    Err(SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!(
            "invalid input syntax for type {}: \"{text}\"",
            OperandType::Tid.catalog_name()
        ),
    })
}

fn coordinates(text: &str) -> Option<TupleIdentifier> {
    let (block, rest) = parse_unsigned_prefix(text, UnsignedBase::Decimal).ok()?;
    let (offset, rest) =
        parse_unsigned_prefix(rest.strip_prefix(',')?, UnsignedBase::Decimal).ok()?;
    rest.strip_prefix(')')?;
    Some(TupleIdentifier {
        block: narrow_uint32(block).ok()?,
        offset: u16::try_from(offset).ok()?,
    })
}

// BlockIdData stores the most significant 16-bit word first. All three words use the Datum's byte order.
const fn exchange_block_words(
    [a, b, c, d, offset_low, offset_high]: TupleIdentifierBytes,
) -> TupleIdentifierBytes {
    [c, d, a, b, offset_low, offset_high]
}

pub(crate) const fn datum_bytes(value: TupleIdentifier) -> TupleIdentifierBytes {
    exchange_block_words(value.to_le_bytes())
}

pub(crate) const fn from_datum_bytes(bytes: TupleIdentifierBytes) -> TupleIdentifier {
    TupleIdentifier::from_le_bytes(exchange_block_words(bytes))
}
