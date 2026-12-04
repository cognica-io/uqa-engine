//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve `UnicodeSet` property aliases and character names against the collation data.

use super::data::{self, Class, PropertyValue};
use crate::SQLError;
use uqa_core::memory::{ProductionControl, ProductionSmallVec};

fn append_loose(
    key: &mut ProductionSmallVec<'_, [u8; 32]>,
    raw: &str,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    for byte in raw.bytes() {
        control.check()?;
        if !(byte.is_ascii_whitespace() || matches!(byte, b'-' | b'_' | 0x0b)) {
            key.push(byte.to_ascii_lowercase())?;
        }
    }
    Ok(())
}

/// ICU folds runs of ASCII space and limits its invariant name buffer to 127 bytes.
fn name_bytes(
    raw: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<([u8; 127], usize)>, SQLError> {
    let mut bytes = [0; 127];
    let mut len = 0;
    for byte in raw.bytes() {
        control.check()?;
        if byte == b' ' && (len == 0 || bytes[len - 1] == b' ') {
            continue;
        }
        let Some(slot) = bytes.get_mut(len) else {
            return Ok(None);
        };
        *slot = byte.to_ascii_uppercase();
        len += 1;
    }
    if len > 0 && bytes[len - 1] == b' ' {
        len -= 1;
    }
    Ok(Some((bytes, len)))
}

pub(super) fn named(raw: &str, control: &ProductionControl<'_>) -> Result<Option<Class>, SQLError> {
    Ok(name_bytes(raw, control)?
        .and_then(|(bytes, len)| data::named_code_point(&bytes[..len]))
        .map(|code| Class::Range(code, code)))
}

/// ICU reads up to four decimal strtoul components and retains the low byte of each.
fn version(mut input: &[u8]) -> [u8; 4] {
    let mut result = [0; 4];
    for part in &mut result {
        while input
            .first()
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == 0x0b)
        {
            input = &input[1..];
        }
        let negative = input.starts_with(b"-");
        if negative || input.starts_with(b"+") {
            input = &input[1..];
        }
        let n = input
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if n == 0 {
            break;
        }
        let magnitude = input[..n].iter().try_fold(0_u64, |value, &digit| {
            value.checked_mul(10)?.checked_add(u64::from(digit - b'0'))
        });
        *part = magnitude.map_or(u8::MAX, |v| {
            let byte = v.to_le_bytes()[0];
            if negative {
                byte.wrapping_neg()
            } else {
                byte
            }
        });
        let Some(next) = input[n..].strip_prefix(b".") else {
            break;
        };
        input = next;
    }
    result
}

pub(super) fn resolve(
    source: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Class>, SQLError> {
    let (name, value) = source.split_once('=').unwrap_or((source, ""));
    let mut key = ProductionSmallVec::<[u8; 32]>::new(*control);
    append_loose(&mut key, name, control)?;
    if value.is_empty() {
        return Ok(data::property(&key));
    }
    let kind = data::property_value(&key);
    match kind {
        Some(PropertyValue::Name) => return named(value, control),
        Some(PropertyValue::Age) => {
            return Ok(
                name_bytes(value, control)?.map(|(bytes, len)| data::age(version(&bytes[..len])))
            );
        }
        Some(PropertyValue::Number) => {
            let (number, end, _) = crate::semantics::parameters::units::c_strtod(value.as_bytes());
            return Ok((end == value.len()).then(|| data::numeric(number)));
        }
        _ => {}
    }
    key.push(b'=')?;
    append_loose(&mut key, value, control)?;
    if let Some(set) = data::property(&key) {
        return Ok(Some(set));
    }
    if let Some(PropertyValue::CombiningClass(rows)) = kind {
        let (number, end, _) = crate::semantics::parameters::units::c_strtod(value.as_bytes());
        if end == value.len() && (0.0..=255.0).contains(&number) && number.fract() == 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            return Ok(Some(data::combining(rows, number as u8)));
        }
    }
    Ok(None)
}
