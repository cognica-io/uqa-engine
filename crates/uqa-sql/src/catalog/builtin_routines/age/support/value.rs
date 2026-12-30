//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apache AGE 1.8 compares graph scalars by their SQL order. Its hash
//! advances a seed on every container transition, key and value. Only
//! the low 32-bit word is returned and the two words rotate independently.
use super::{AGEFunction, AGEIndexFunction, AGEOperator};
use crate::{
    expr::hashing::{hash_bytes_uint32_extended, hash_bytes_with_check, hash_int8_extended},
    SQLError,
};
use uqa_core::{
    agtype,
    memory::{ProductionControl, ProductionSmallVec, ProductionVec},
    DecimalValue, Value,
};

#[derive(Clone, Copy)]
enum HashPurpose {
    Procedure,
    Index,
}

impl AGEIndexFunction {
    /// AGE's public hash distinguishes integer, float and numeric encodings.
    /// An index must put all numbers equal under the comparator in one bucket.
    pub(crate) fn value_bucket(
        value: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<i32, SQLError> {
        hash(value, HashPurpose::Index, control)
    }

    pub(crate) fn evaluate(
        self,
        args: &[Value],
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        control.check()?;
        if self.strict() && args.iter().any(|value| matches!(value, Value::Null)) {
            return Ok(Value::Null);
        }
        let value = match (self, args) {
            (Self::CompareGraphIDs, [Value::Int(a), Value::Int(b)]) => a.cmp(b) as i32,
            (Self::HashGraphID | Self::HashValue, [Value::Null]) => 0,
            (Self::HashGraphID, [Value::Int(id)]) => ((id >> u32::BITS) ^ id) as i32,
            (Self::CompareValues, [a, b]) => {
                let an = matches!(a, Value::Null);
                let bn = matches!(b, Value::Null);
                if an || bn {
                    an.cmp(&bn) as i32
                } else {
                    AGEOperator::order(a, b, control)? as i32
                }
            }
            (Self::HashValue, [v]) => hash(v, HashPurpose::Procedure, control)?,
            (Self::CompareGINKeys, [Value::Str(a), Value::Str(b)]) => compare_keys(a, b, control)?,
            _ => {
                return Err(SQLError::Internal(
                    "invalid AGE index support arguments".into(),
                ))
            }
        };
        Ok(Value::Int(i64::from(value)))
    }
}

/// The GIN procedure exposes the first differing byte subtraction, not
/// just its sign. Prefixes are ordered by length.
fn compare_keys(a: &str, b: &str, control: &ProductionControl<'_>) -> Result<i32, SQLError> {
    for (x, y) in a.as_bytes().chunks(4096).zip(b.as_bytes().chunks(4096)) {
        control.check()?;
        if let Some((l, r)) = x.iter().zip(y).find(|(l, r)| l != r) {
            return Ok(i32::from(*l) - i32::from(*r));
        }
    }
    Ok(a.len().cmp(&b.len()) as i32)
}

enum Event<'a> {
    Value(&'a Value),
    Field(&'a str, &'a Value),
    EndArray,
    EndObject,
}

const INITIAL_SEED: u64 = 0xF0F0_F0F0;
const ARRAY_SHIFT: u32 = 4;
const OBJECT_SHIFT: u32 = 6;
const ARRAY_DEPTH: usize = 64;

fn hash(
    value: &Value,
    purpose: HashPurpose,
    control: &ProductionControl<'_>,
) -> Result<i32, SQLError> {
    let decoded = agtype::rendered(value)
        .map(|s| AGEFunction::decode(s, control))
        .transpose()?;
    let v = decoded.as_deref().unwrap_or(value);
    let mut pending = ProductionSmallVec::<[Event<'_>; 8]>::new(*control);
    pending.push(Event::Value(v))?;
    let mut depth = 0;
    let mut seed = INITIAL_SEED;
    // The iterator encloses a bare scalar in a raw array. It emits one
    // start token without applying the normal array seed shift.
    if !matches!(v, Value::List(_) | Value::Map(_)) || agtype::entity_kind(v).is_some() {
        seed = seed.rotate_left(1);
    }
    let mut result = 0_u32;
    while let Some(event) = pending.pop() {
        control.check()?;
        match event {
            Event::EndArray => {
                depth -= 1;
                seed = seed.rotate_right(ARRAY_SHIFT);
            }
            Event::EndObject => seed = seed.rotate_right(ARRAY_SHIFT),
            Event::Field(key, value) => {
                result = result.rotate_left(1)
                    ^ hash_bytes_with_check(key.as_bytes(), seed, || control.check())? as u32;
                pending.push(Event::Value(value))?;
            }
            Event::Value(Value::List(values)) => {
                depth += 1;
                if depth > ARRAY_DEPTH {
                    return Err(SQLError::Routine {
                        sqlstate: "54000".into(),
                        message: format!(
                            "{}: array nesting depth exceeds {ARRAY_DEPTH}",
                            AGEIndexFunction::HashValue.name()
                        ),
                    });
                }
                seed = seed.rotate_left(ARRAY_SHIFT);
                pending.push(Event::EndArray)?;
                for child in values.iter().rev() {
                    pending.push(Event::Value(child))?;
                }
            }
            Event::Value(value @ Value::Map(fields)) if agtype::entity_kind(value).is_none() => {
                seed = seed.rotate_left(OBJECT_SHIFT);
                pending.push(Event::EndObject)?;
                let mut ordered = ProductionVec::new(*control);
                ordered.reserve(fields.len())?;
                for (k, v) in fields {
                    ordered.push_copy((k.as_str(), v))?;
                }
                uqa_core::ordering::sort_by_with_control(
                    ordered.as_mut_slice(),
                    &mut || control.check(),
                    |a, b, _| Ok(agtype::jsonb_key_cmp(a.0, b.0)),
                )?;
                for &(k, child) in ordered.iter().rev() {
                    pending.push(Event::Field(k, child))?;
                }
            }
            Event::Value(value) => {
                result = result.rotate_left(1) ^ scalar(value, seed, purpose, control)?;
            }
        }
        seed = seed.rotate_left(1);
    }
    Ok(result.cast_signed())
}

/// AGE passes entity identities through the floating-point Datum conversion
/// before invoking the int8 hash procedure.
fn entity(id: i64, seed: u64) -> u32 {
    hash_int8_extended((id as f64).to_bits().cast_signed(), seed) as u32
}

fn scalar(
    value: &Value,
    seed: u64,
    purpose: HashPurpose,
    control: &ProductionControl<'_>,
) -> Result<u32, SQLError> {
    use crate::catalog::node_tree::hash_numeric_with_control;
    let part = match value {
        Value::Int(i) if matches!(purpose, HashPurpose::Index) => {
            let n = DecimalValue::from_i64_with_control(*i, control)?;
            hash_numeric_with_control(&n, seed, control)?
        }
        Value::Float(f) if matches!(purpose, HashPurpose::Index) => {
            let n = DecimalValue::from_f64_exact_with_control(*f, control)?;
            hash_numeric_with_control(&n, seed, control)?
        }
        Value::Null => seed.wrapping_add(1),
        Value::Bool(b) => hash_bytes_uint32_extended(u32::from(*b), seed),
        Value::Int(i) => hash_int8_extended(*i, seed),
        Value::Float(f) if *f == 0.0 => seed,
        Value::Float(f) => {
            let n = if f.is_nan() { f64::NAN } else { *f };
            hash_bytes_with_check(&n.to_ne_bytes(), seed, || control.check())?
        }
        Value::Decimal(d) => hash_numeric_with_control(d, seed, control)?,
        Value::Str(s) => hash_bytes_with_check(s.as_bytes(), seed, || control.check())?,
        _ => {
            if let Some(id) = agtype::entity_id(value) {
                return Ok(entity(id, seed));
            }
            if let Some(path) = agtype::path_elements(value) {
                let mut h = 0_u32;
                for component in path {
                    control.check()?;
                    let id = agtype::entity_id(component)
                        .ok_or_else(|| SQLError::Internal("invalid graph path element".into()))?;
                    h = h.rotate_left(1) ^ entity(id, seed);
                }
                return Ok(h);
            }
            return Err(SQLError::Internal("invalid AGE scalar".into()));
        }
    };
    Ok(part as u32)
}
