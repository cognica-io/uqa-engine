//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE arithmetic shared by Cypher and SQL operators. The caller supplies
//! decoded graph values and owns SQL domain conversion and nullability.

use crate::agtype::{self, AGEConversionError as Error};
use crate::{DecimalValue, Value};

const MAX_EXACT_F64_INTEGER: i64 = 1_i64 << f64::MANTISSA_DIGITS;

pub fn exact_i64_to_f64(value: i64, context: &str) -> Result<f64, Error> {
    if (-MAX_EXACT_F64_INTEGER..=MAX_EXACT_F64_INTEGER).contains(&value) {
        Ok(value as f64)
    } else {
        Err(Error::invalid(format!(
            "{context} {value} cannot be represented exactly as a float"
        )))
    }
}

pub fn number_as_f64(v: &Value) -> Result<Option<f64>, Error> {
    match v {
        Value::Int(n) => exact_i64_to_f64(*n, "integer operand").map(Some),
        Value::Float(f) => Ok(Some(*f)),
        Value::Decimal(d) => d.to_f64().map(Some).ok_or_else(|| {
            Error::invalid(format!(
                "numeric value {d:?} cannot be represented as a float"
            ))
        }),
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Power,
}

fn zero_divisor() -> Error {
    Error {
        sqlstate: "22012",
        message: "division by zero".into(),
        detail: None,
    }
}

fn container(v: &Value) -> bool {
    matches!(v, Value::List(_) | Value::Map(_)) && agtype::entity_kind(v).is_none()
}
fn numeric(value: &Value) -> Option<DecimalValue> {
    match value {
        Value::Decimal(v) => Some(v.clone()),
        Value::Float(v) => DecimalValue::from_double_precision(*v),
        Value::Int(v) => Some(DecimalValue::from_i64(*v)),
        _ => None,
    }
}

impl Arithmetic {
    pub const MIXED: &[Self] = &[
        Self::Add,
        Self::Subtract,
        Self::Multiply,
        Self::Divide,
        Self::Remainder,
    ];
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Remainder => "%",
            Self::Power => "^",
        }
    }
    pub const fn function(self, mixed: bool) -> &'static str {
        macro_rules! name {
            ($suffix:literal) => {
                if mixed {
                    concat!("agtype_any_", $suffix)
                } else {
                    concat!("agtype_", $suffix)
                }
            };
        }
        match self {
            Self::Add => name!("add"),
            Self::Subtract => name!("sub"),
            Self::Multiply => name!("mul"),
            Self::Divide => name!("div"),
            Self::Remainder => name!("mod"),
            Self::Power => name!("pow"),
        }
    }

    pub fn apply(self, lhs: &Value, rhs: &Value) -> Result<Value, Error> {
        if container(lhs) || container(rhs) {
            return match self {
                Self::Add => concatenate(lhs, rhs),
                Self::Subtract => remove(lhs, rhs),
                _ => Err(scalar_required()),
            };
        }
        if matches!(lhs, Value::Null) || matches!(rhs, Value::Null) {
            return Ok(Value::Null);
        }
        if let (Value::Int(a), Value::Int(b)) = (lhs, rhs) {
            return Ok(match self {
                Self::Add => Value::Int(a.wrapping_add(*b)),
                Self::Subtract => Value::Int(a.wrapping_sub(*b)),
                Self::Multiply => Value::Int(a.wrapping_mul(*b)),
                Self::Divide if *b == 0 => return Err(zero_divisor()),
                Self::Divide => Value::Int(a.wrapping_div(*b)),
                Self::Remainder if *b == 0 => Value::Int(*a),
                Self::Remainder => Value::Int(a.wrapping_rem(*b)),
                Self::Power => Value::Float(
                    exact_i64_to_f64(*a, "integer operand")?
                        .powf(exact_i64_to_f64(*b, "integer operand")?),
                ),
            });
        }
        if agtype::is_number(lhs) && agtype::is_number(rhs) {
            if matches!(lhs, Value::Decimal(_)) || matches!(rhs, Value::Decimal(_)) {
                if let (Some(a), Some(b)) = (numeric(lhs), numeric(rhs)) {
                    let result = match self {
                        Self::Add => a.checked_add(&b),
                        Self::Subtract => a.checked_sub(&b),
                        Self::Multiply => a.checked_mul(&b),
                        Self::Divide | Self::Remainder if b.is_zero() => return Err(zero_divisor()),
                        Self::Divide => a.checked_div_postgres(&b),
                        Self::Remainder => a.checked_rem(&b),
                        Self::Power => a.checked_pow_postgres(&b),
                    };
                    return result.map(Value::Decimal).ok_or_else(overflow);
                }
            }
            if let (Some(a), Some(b)) = (number_as_f64(lhs)?, number_as_f64(rhs)?) {
                return Ok(Value::Float(match self {
                    Self::Add => a + b,
                    Self::Subtract => a - b,
                    Self::Multiply => a * b,
                    Self::Divide if b == 0.0 => return Err(zero_divisor()),
                    Self::Divide => a / b,
                    Self::Remainder => a % b,
                    Self::Power => a.powf(b),
                }));
            }
        }
        if self == Self::Add {
            if matches!(lhs, Value::Str(_)) || matches!(rhs, Value::Str(_)) {
                if let (Some(a), Some(b)) = (concat_fragment(lhs), concat_fragment(rhs)) {
                    return Ok(Value::Str(format!("{a}{b}")));
                }
            }
            return concatenate(lhs, rhs);
        }
        Err(Error::invalid(format!(
            "Invalid input parameter types for {}",
            self.function(false)
        )))
    }
}
fn scalar_required() -> Error {
    Error::invalid("must be scalar value, not array or object")
}
fn overflow() -> Error {
    Error {
        sqlstate: "22003",
        message: "value overflows numeric format".into(),
        detail: None,
    }
}
pub fn negate(value: &Value) -> Result<Value, Error> {
    match value {
        Value::Int(n) => Ok(Value::Int(n.wrapping_neg())),
        Value::Float(f) => Ok(Value::Float(-f)),
        Value::Decimal(d) => DecimalValue::from_i64(0)
            .checked_sub(d)
            .map(Value::Decimal)
            .ok_or_else(overflow),
        Value::Null => Ok(Value::Null),
        v if container(v) => Err(scalar_required()),
        _ => Err(Error::invalid(
            "Invalid input parameter type for agtype_neg",
        )),
    }
}

fn indices(v: &Value) -> &[Value] {
    if let Value::List(values) = v {
        values
    } else {
        std::slice::from_ref(v)
    }
}

fn remove(lhs: &Value, rhs: &Value) -> Result<Value, Error> {
    let expected = |ty: &str, value: &Value| {
        Error::invalid(format!(
            "expected agtype {ty}, not agtype {}",
            agtype::agtype_type_name(value)
        ))
    };
    match lhs {
        Value::Map(row) if container(lhs) => {
            let mut row = row.clone();
            for item in indices(rhs) {
                let Value::Str(key) = item else {
                    return Err(expected("string", item));
                };
                row.remove(key);
            }
            Ok(Value::Map(row))
        }
        Value::List(items) => {
            let mut deleted = std::collections::BTreeSet::new();
            for item in indices(rhs) {
                let Value::Int(i) = item else {
                    return Err(expected("integer", item));
                };
                if let Some(index) = list_index(items.len(), *i) {
                    deleted.insert(index);
                }
            }
            Ok(Value::List(
                items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !deleted.contains(i))
                    .map(|(_, v)| v.clone())
                    .collect(),
            ))
        }
        _ => Err(Error::invalid(
            "must be object or array, not a scalar value",
        )),
    }
}
pub fn list_index(len: usize, index: i64) -> Option<usize> {
    if index < 0 {
        len.checked_sub(usize::try_from(index.unsigned_abs()).ok()?)
    } else {
        usize::try_from(index).ok().filter(|i| *i < len)
    }
}
fn concat_fragment(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Int(n) => Some(n.to_string()),
        Value::Float(f) => Some(agtype::format_float_agtype(*f)),
        Value::Decimal(d) => Some(d.to_sql_string()),
        Value::Bool(_) => Some(String::new()),
        _ => None,
    }
}

pub fn concatenate(lhs: &Value, rhs: &Value) -> Result<Value, Error> {
    match (lhs, rhs) {
        (Value::List(a), Value::List(b)) => {
            let mut out = a.clone();
            out.extend(b.iter().cloned());
            Ok(Value::List(out))
        }
        // `[1, 2] + 3` appends, `3 + [1, 2]` prepends.
        (Value::List(a), b) => {
            let mut out = a.clone();
            out.push(b.clone());
            Ok(Value::List(out))
        }
        (a, Value::List(b)) => {
            let mut out = vec![a.clone()];
            out.extend(b.iter().cloned());
            Ok(Value::List(out))
        }
        (Value::Map(a), Value::Map(b)) => {
            let mut out = a.clone();
            for (k, v) in b {
                out.insert(k.clone(), v.clone());
            }
            Ok(Value::Map(out))
        }
        (Value::Map(_), _) => Err(Error::invalid(
            "invalid right operand for agtype concatenation",
        )),
        (_, Value::Map(_)) => Err(Error::invalid(
            "invalid left operand for agtype concatenation",
        )),
        _ => Ok(Value::List(vec![lhs.clone(), rhs.clone()])),
    }
}
