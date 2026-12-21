//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fold the same JSONB iterator that supplies the ordering operators.

use super::{
    walk::{Event, Input, Scalar, Stream},
    ProductionControl, Result, ARRAY, OBJECT,
};
use crate::expr::hashing::{hash_bytes_uint32_extended, hash_bytes_with_check};
use uqa_core::Value;

/// The extended function rotates the two 32-bit words independently. At
/// seed zero the low word is also the ordinary `PostgreSQL` hash.
fn rotate(hash: u64) -> u64 {
    let low = (hash as u32).rotate_left(1);
    let high = ((hash >> 32) as u32).rotate_left(1);
    (u64::from(high) << 32) | u64::from(low)
}

pub(in crate::expr) fn hash_jsonb_with_control(
    value: &Value,
    seed: u64,
    control: &ProductionControl<'_>,
) -> Result<u64> {
    let payload;
    let node;
    let input = if let Value::Datum(datum) = value {
        payload = crate::expr::datums::payload(datum, control)?;
        Input::Bytes(payload.bytes())
    } else {
        node = super::super::input(value, control)?;
        Input::Node(&node)
    };
    let mut entries = Stream::new(input, control)?;
    let mut hash = 0;
    let mut root = true;
    while let Some(event) = entries.next(control)? {
        match event {
            Event::Begin(container, _) => {
                if root && container.count == 0 {
                    return Ok(seed);
                }
                root = false;
                let tag = u64::from(if container.object { OBJECT } else { ARRAY });
                hash ^= (tag << 32) | tag;
            }
            Event::End(_) => {}
            Event::Scalar(scalar, _) => {
                let contribution = match scalar {
                    Scalar::Null => seed.wrapping_add(1),
                    Scalar::Bool(value) if seed != 0 => {
                        hash_bytes_uint32_extended(u32::from(value), seed)
                    }
                    Scalar::Bool(true) => 2,
                    Scalar::Bool(false) => 4,
                    Scalar::String(span) => {
                        hash_bytes_with_check(span.bytes()?, seed, || control.check())?
                    }
                    Scalar::Number(number) => crate::catalog::node_tree::hash_numeric_with_control(
                        &*number.decimal(control)?,
                        seed,
                        control,
                    )?,
                };
                hash = rotate(hash) ^ contribution;
            }
        }
    }
    Ok(hash)
}
