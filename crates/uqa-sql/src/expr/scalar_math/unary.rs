//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Unary operations share their selected catalog identity and admitted input.

use super::{Produced, ProductionControl, Result, SQLError, Value};
use crate::catalog::builtin_routines::UnaryFunction;
use sha2::Digest;

const CHECK_INTERVAL_BYTES: usize = 4096;

pub(in crate::expr) fn evaluate(
    operation: UnaryFunction,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use UnaryFunction::{
        MinScale, Scale, TrimScale, CRC32, CRC32C, SHA224, SHA256, SHA384, SHA512,
    };

    control.check()?;
    if matches!(value, Value::Null) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    match operation {
        Scale | MinScale | TrimScale => {
            let converted;
            let number = if let Value::Decimal(number) = value {
                number
            } else {
                converted = crate::expr::conversion::to_decimal_with_control(value, control)?;
                &*converted
            };
            if operation == TrimScale {
                let (result, memory) = number.trim_scale_with_control(control)?.into_parts();
                return Ok(control.finish(Value::Decimal(result), memory)?);
            }
            let scale = if operation == Scale {
                number.display_scale()
            } else {
                number.minimum_scale_with_control(control)?
            };
            let result = scale.map_or(Value::Null, |places| Value::Int(i64::from(places)));
            Ok(control.finish(result, control.empty_reservation())?)
        }
        CRC32 | CRC32C | SHA224 | SHA256 | SHA384 | SHA512 => {
            let Some(payload) = crate::expr::datums::binary_payload(value, control)? else {
                return Err(SQLError::TypeMismatch(format!(
                    "{}: expected bytea, got {value:?}",
                    operation.entry().name
                )));
            };
            let bytes = payload.bytes();
            let checksum = match operation {
                SHA224 => return digest::<sha2::Sha224>(bytes, control),
                SHA256 => return digest::<sha2::Sha256>(bytes, control),
                SHA384 => return digest::<sha2::Sha384>(bytes, control),
                SHA512 => return digest::<sha2::Sha512>(bytes, control),
                CRC32 => {
                    let mut hasher = crc32fast::Hasher::new();
                    for chunk in bytes.chunks(CHECK_INTERVAL_BYTES) {
                        control.check()?;
                        hasher.update(chunk);
                    }
                    hasher.finalize()
                }
                CRC32C => crc32c(bytes, control)?,
                _ => unreachable!("selected bytea routine"),
            };
            Ok(control.finish(Value::Int(i64::from(checksum)), control.empty_reservation())?)
        }
    }
}

fn digest<D: Digest>(bytes: &[u8], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let mut hasher = D::new();
    for chunk in bytes.chunks(CHECK_INTERVAL_BYTES) {
        control.check()?;
        hasher.update(chunk);
    }
    let output = hasher.finalize();
    let memory = control.reserve(output.len())?;
    Ok(control.finish(Value::Bytes(output.to_vec()), memory)?)
}

fn crc32c(bytes: &[u8], control: &ProductionControl<'_>) -> Result<u32> {
    const CASTAGNOLI_REVERSED: u32 = 0x82f6_3b78;
    let mut crc = u32::MAX;
    for byte in bytes {
        control.check()?;
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (CASTAGNOLI_REVERSED & mask);
        }
    }
    Ok(!crc)
}
