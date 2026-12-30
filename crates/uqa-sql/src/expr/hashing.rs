//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 hash primitives (`common/hashfn.c`) shared by hash partitioning and SQL hash support functions.

use crate::{catalog::collations::InputCollation, SQLError};
use uqa_core::{fixed_char_comparison_text_with_control, memory::ProductionControl, Value};

/// Each ordinary hash is the low word of its extended hash with a zero seed.
pub(crate) fn type_hash(
    ty: &crate::ColumnType,
    value: &Value,
    seed: u64,
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<u64>, SQLError> {
    use crate::ColumnType;
    control.check()?;
    let hash = match (ty, value) {
        (
            ColumnType::SmallInteger | ColumnType::Integer | ColumnType::BigInteger,
            Value::Int(n),
        ) => Ok(hash_int8_extended(*n, seed)),
        (ColumnType::Boolean, Value::Bool(value)) => {
            Ok(hash_bytes_uint32_extended(u32::from(*value), seed))
        }
        (ColumnType::Bytea, Value::Bytes(bytes)) => {
            Ok(hash_bytes_with_check(bytes, seed, || control.check())?)
        }
        (
            ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_),
            Value::Str(text) | Value::FixedChar(text),
        ) => hash_string(ty, text, seed, collation, control),
        (ColumnType::Domain { base, .. }, _) => {
            return type_hash(base, value, seed, collation, control)
        }

        (ColumnType::JSONB, _) => crate::expr::json::hash_jsonb_with_control(value, seed, control),
        (ColumnType::Numeric { .. }, _) => {
            let converted;
            let number = if let Value::Decimal(number) = value {
                number
            } else {
                converted = crate::expr::conversion::to_decimal_with_control(value, control)?;
                &*converted
            };
            crate::catalog::node_tree::hash_numeric_with_control(number, seed, control)
        }
        (ColumnType::LogSequenceNumber, Value::LogSequenceNumber(position)) => {
            Ok(hash_int8_extended(position.0.cast_signed(), seed))
        }
        (ColumnType::TupleIdentifier, Value::TupleIdentifier(tuple)) => {
            let bytes = crate::expr::tuple_identifier::datum_bytes(*tuple);
            Ok(hash_bytes_extended(&bytes, seed))
        }
        _ => return Ok(None),
    }?;
    Ok(Some(hash))
}

pub(crate) fn hash_string(
    ty: &crate::ColumnType,
    text: &str,
    seed: u64,
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    let text = if matches!(
        ty,
        crate::ColumnType::Bpchar | crate::ColumnType::Character(_)
    ) {
        fixed_char_comparison_text_with_control(text, control)?
    } else {
        text
    };
    let bytes = collation.equality_bytes("string hashing", text, control)?;
    Ok(hash_bytes_with_check(&bytes, seed, || control.check())?)
}

/// The index and the SQL support routine use the same low word.
/// A type without a native scalar routine uses its canonical equality key.
pub fn hash_index_value(
    ty: &crate::ColumnType,
    value: &Value,
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<i32>, SQLError> {
    Ok(type_hash(ty, value, 0, collation, control)?.map(|hash| hash as i32))
}

/// Compute a signed hash code for a potentially large canonical index key.
pub fn hash_index_bytes(bytes: &[u8], control: &ProductionControl<'_>) -> Result<i32, SQLError> {
    Ok(hash_bytes_with_check(bytes, 0, || control.check())? as i32)
}

/// The 32-bit `PostgreSQL` hash of a byte string, also used for heavyweight lock tags.
pub fn hash_bytes(bytes: &[u8]) -> u32 {
    hash_bytes_extended(bytes, 0) as u32
}

/// `hash_bytes_extended`: Jenkins lookup3 over a byte string with a 64-bit seed.
pub(crate) fn hash_bytes_extended(bytes: &[u8], seed: u64) -> u64 {
    let Ok(hash) = hash_bytes_with_check(bytes, seed, || Ok::<(), std::convert::Infallible>(()));
    hash
}

pub(crate) fn hash_bytes_with_check<E>(
    bytes: &[u8],
    seed: u64,
    check: impl Fn() -> Result<(), E>,
) -> Result<u64, E> {
    let length = u32::try_from(bytes.len()).expect("SQL value length fits PostgreSQL's int width");
    let mut a = 0x9e37_79b9_u32.wrapping_add(length).wrapping_add(3_923_095);
    let mut b = a;
    let mut c = a;
    if seed != 0 {
        a = a.wrapping_add((seed >> 32) as u32);
        b = b.wrapping_add(seed as u32);
        (a, b, c) = mix(a, b, c);
    }

    let (chunks, tail) = bytes.as_chunks::<12>();
    for (index, chunk) in chunks.iter().enumerate() {
        if index.is_multiple_of(256) {
            check()?;
        }
        a = a.wrapping_add(u32::from_le_bytes(
            chunk[0..4].try_into().expect("chunk width"),
        ));
        b = b.wrapping_add(u32::from_le_bytes(
            chunk[4..8].try_into().expect("chunk width"),
        ));
        c = c.wrapping_add(u32::from_le_bytes(
            chunk[8..12].try_into().expect("chunk width"),
        ));
        (a, b, c) = mix(a, b, c);
    }
    for (index, byte) in tail.iter().take(4).enumerate() {
        a = a.wrapping_add(u32::from(*byte) << (index * 8));
    }
    for (index, byte) in tail.iter().skip(4).take(4).enumerate() {
        b = b.wrapping_add(u32::from(*byte) << (index * 8));
    }
    for (index, byte) in tail.iter().skip(8).enumerate() {
        c = c.wrapping_add(u32::from(*byte) << ((index + 1) * 8));
    }
    let (_, b, c) = final_mix(a, b, c);
    Ok((u64::from(b) << 32) | u64::from(c))
}

/// Fold the two halves of a signed integer as `PostgreSQL` does for its cross-width integer hash family.
pub(crate) fn hash_int8_extended(value: i64, seed: u64) -> u64 {
    let low = value as u32;
    let high = (value >> u32::BITS) as u32;
    let folded = low ^ if value >= 0 { high } else { !high };
    hash_bytes_uint32_extended(folded, seed)
}

/// `hash_bytes_uint32_extended`: the same hash over one 32-bit word. With seed 0 its low half equals `hash_bytes_uint32`, the 32-bit hash of `hash_uint32`.
pub(crate) fn hash_bytes_uint32_extended(value: u32, seed: u64) -> u64 {
    let mut a = 0x9e37_79b9_u32
        .wrapping_add(u32::try_from(std::mem::size_of::<u32>()).expect("u32 width"))
        .wrapping_add(3_923_095);
    let mut b = a;
    let mut c = a;
    if seed != 0 {
        a = a.wrapping_add((seed >> 32) as u32);
        b = b.wrapping_add(seed as u32);
        (a, b, c) = mix(a, b, c);
    }
    a = a.wrapping_add(value);
    let (_, b, c) = final_mix(a, b, c);
    (u64::from(b) << 32) | u64::from(c)
}

fn mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(c);
    a ^= c.rotate_left(4);
    c = c.wrapping_add(b);
    b = b.wrapping_sub(a);
    b ^= a.rotate_left(6);
    a = a.wrapping_add(c);
    c = c.wrapping_sub(b);
    c ^= b.rotate_left(8);
    b = b.wrapping_add(a);
    a = a.wrapping_sub(c);
    a ^= c.rotate_left(16);
    c = c.wrapping_add(b);
    b = b.wrapping_sub(a);
    b ^= a.rotate_left(19);
    a = a.wrapping_add(c);
    c = c.wrapping_sub(b);
    c ^= b.rotate_left(4);
    b = b.wrapping_add(a);
    (a, b, c)
}

fn final_mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(14));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(11));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(25));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(16));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(4));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(14));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(24));
    (a, b, c)
}
