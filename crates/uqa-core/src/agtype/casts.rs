//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE typecast expressions and conversions shared with SQL record columns.

use super::{agtype_type_name, entity_kind, render, render_json, CypherResultType as Output};
use crate::{DecimalValue, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typecast {
    Integer,
    Numeric,
    Float,
    Boolean,
    Entity(super::EntityKind),
    SQL(Output),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AGEConversionError {
    pub sqlstate: &'static str,
    pub message: String,
    pub detail: Option<String>,
}

impl AGEConversionError {
    pub(super) fn invalid(reason: impl Into<String>) -> Self {
        Self {
            sqlstate: "22023",
            message: reason.into(),
            detail: None,
        }
    }
    fn syntax(name: &str, input: &str) -> Self {
        Self {
            sqlstate: "22P02",
            message: format!("invalid input syntax for type {name}: \"{input}\""),
            detail: None,
        }
    }
    fn overflow() -> Self {
        Self {
            sqlstate: "22003",
            message: "integer out of range".into(),
            detail: None,
        }
    }
}
fn invalid_cast(value: &Value, target: &str) -> AGEConversionError {
    let kind = match value {
        Value::List(_) | Value::Array(_) => "array",
        Value::Map(_) if entity_kind(value).is_none() => "object",
        _ => agtype_type_name(value),
    };
    AGEConversionError::invalid(format!("cannot cast agtype {kind} to {target}"))
}

type Result<T> = std::result::Result<T, AGEConversionError>;

/// SQL integer columns read a string as an agtype value before coercion.
fn integer_input(value: Value, min: i64, max: i64) -> Result<Value> {
    let value = match value {
        Value::Str(s) => decode_text(&s)?,
        value => value,
    };
    let out = match value {
        Value::Null => return Ok(Value::Null),
        Value::Int(n) => n,
        Value::Float(n) => {
            let n = n.round_ties_even();
            if !n.is_finite() || n < i64::MIN as f64 || n >= -(i64::MIN as f64) {
                return Err(AGEConversionError::overflow());
            }
            n as i64
        }
        Value::Decimal(n) => n
            .round_dp(0)
            .to_i64_trunc()
            .ok_or_else(AGEConversionError::overflow)?,
        Value::Bool(b) => i64::from(b),
        other => return Err(invalid_cast(&other, "type int")),
    };
    if !(min..=max).contains(&out) {
        return Err(AGEConversionError::overflow());
    }
    Ok(Value::Int(out))
}

pub fn decode_with_control(
    input: &str,
    control: &crate::memory::ProductionControl<'_>,
) -> std::result::Result<crate::memory::Budgeted<Value>, crate::json::JSONReadError> {
    control.with_value_decoder(|decoder| decoder.agtype(input))
}

pub fn decode_text(input: &str) -> Result<Value> {
    decode_with_control(input, &crate::memory::ProductionControl::uncontrolled())
        .map(|value| value.into_parts().0)
        .map_err(|_| AGEConversionError {
            sqlstate: "22P02",
            message: "invalid input syntax for type agtype".into(),
            detail: Some(format!("Expected agtype value, but found \"{input}\".")),
        })
}

impl Typecast {
    /// AGE syntax distinguishes its graph scalar casts from ordinary SQL type names.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            super::KIND_VERTEX => Self::Entity(super::EntityKind::Vertex),
            super::KIND_EDGE => Self::Entity(super::EntityKind::Edge),
            super::KIND_PATH => Self::Entity(super::EntityKind::Path),
            "int" | "integer" => Self::Integer,
            "numeric" => Self::Numeric,
            "float" => Self::Float,
            "bool" | "boolean" => Self::Boolean,
            "int2" => Self::SQL(Output::Int2),
            "int4" => Self::SQL(Output::Int4),
            "int8" => Self::SQL(Output::Int8),
            "float8" => Self::SQL(Output::Float8),
            "text" => Self::SQL(Output::Text),
            "graphid" => Self::SQL(Output::GraphID),
            "agtype" => Self::SQL(Output::AGType),
            "json" => Self::SQL(Output::JSON),
            "jsonb" => Self::SQL(Output::JSONB),
            _ => return None,
        })
    }
    pub const fn output(self) -> Output {
        match self {
            Self::SQL(ty) => ty,
            _ => Output::AGType,
        }
    }
    pub fn apply(self, value: Value) -> Result<Value> {
        if matches!(value, Value::Null) {
            return Ok(value);
        }
        if !matches!(self, Self::SQL(_) | Self::Entity(_))
            && matches!(value, Value::List(_) | Value::Map(_) | Value::Array(_))
        {
            return Err(AGEConversionError::invalid(if self == Self::Numeric {
                "typecast argument must resolve to a scalar value"
            } else {
                "typecast argument must be a scalar value"
            }));
        }
        match self {
            Self::Entity(kind) => entity(kind, value),
            Self::Integer => match value {
                Value::Str(s) => s
                    .trim()
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| AGEConversionError::syntax(Output::Int8.name(), &s)),
                value => integer_input(value, i64::MIN, i64::MAX),
            },
            Self::Boolean => match value {
                Value::Bool(_) => Ok(value),
                Value::Int(n) => Ok(Value::Bool(n != 0)),
                _ => Err(AGEConversionError::invalid(
                    "typecast expression must be an integer or a boolean",
                )),
            },
            Self::Float | Self::SQL(Output::Float8) => match value {
                Value::Int(n) => Ok(Value::Float(n as f64)),
                Value::Float(_) => Ok(value),
                Value::Decimal(d) => d
                    .to_f64()
                    .map(Value::Float)
                    .ok_or_else(|| invalid_cast(&Value::Decimal(d), "type float")),
                Value::Str(s) => s
                    .trim()
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|_| AGEConversionError::syntax(Output::Float8.name(), &s)),
                _ if self == Self::Float => Err(number_required()),
                _ => Err(invalid_cast(&value, "type float")),
            },
            Self::Numeric => Ok(Value::Decimal(match value {
                Value::Int(n) => DecimalValue::from_i64(n),
                Value::Float(n) => {
                    DecimalValue::from_double_precision(n).ok_or_else(number_required)?
                }
                Value::Decimal(d) => d,
                Value::Str(s) => DecimalValue::parse(&s)
                    .ok_or_else(|| AGEConversionError::syntax(super::NUMERIC, &s))?,
                _ => return Err(number_required()),
            })),
            Self::SQL(ty) => match ty {
                Output::Int2 => integer_input(value, i64::from(i16::MIN), i64::from(i16::MAX)),
                Output::Int4 => integer_input(value, i64::from(i32::MIN), i64::from(i32::MAX)),
                Output::Int8 => integer_input(value, i64::MIN, i64::MAX),
                Output::GraphID if !matches!(value, Value::Int(_)) => {
                    Err(invalid_cast(&value, "type graphid"))
                }
                Output::Text => match value {
                    Value::Str(_) => Ok(value),
                    Value::Float(f) => Ok(Value::Str(super::format_float_pg(f))),
                    Value::Decimal(d) => Ok(Value::Str(d.to_sql_string())),
                    _ if entity_kind(&value).is_some() => {
                        Err(AGEConversionError::invalid(format!(
                            "agtype_value_to_text: unsupported argument agtype {}",
                            super::agtype_type_ordinal(&value)
                        )))
                    }
                    _ => Ok(Value::Str(render(&value))),
                },
                Output::JSON | Output::JSONB => {
                    if !matches!(
                        &value,
                        Value::Map(_) | Value::List(_) | Value::Array(_) | Value::Str(_)
                    ) {
                        return Err(invalid_cast(&value, "json"));
                    }
                    let text = render_json(&value);
                    Ok(if ty == Output::JSONB {
                        Value::JsonB(text)
                    } else {
                        Value::Json(text)
                    })
                }
                Output::Boolean if !matches!(value, Value::Bool(_)) => {
                    Err(invalid_cast(&value, "type boolean"))
                }
                _ => Ok(value),
            },
        }
    }
}
fn number_required() -> AGEConversionError {
    AGEConversionError::invalid("typecast expression must be a number or a string")
}

fn entity(kind: super::EntityKind, value: Value) -> Result<Value> {
    use super::EntityKind::{Edge, Path, Vertex};
    if kind == Path {
        let Value::List(elements) = value else {
            return Err(AGEConversionError::invalid(
                if matches!(&value, Value::Map(_)) && entity_kind(&value).is_none() {
                    "path typecast argument must resolve to an array"
                } else {
                    "typecast argument is not a valid path"
                },
            ));
        };
        if elements.len() < 3
            || elements.len().is_multiple_of(2)
            || !elements
                .iter()
                .zip([Vertex, Edge].into_iter().cycle())
                .all(|(item, expected)| entity_kind(item) == Some(expected))
        {
            return Err(AGEConversionError::invalid(
                "typecast argument is not a valid path",
            ));
        }
        return Ok(super::path_to_value(elements));
    }
    let name = kind.name();
    let object_required = || {
        AGEConversionError::invalid(format!(
            "{name} typecast argument must resolve to an object"
        ))
    };
    if entity_kind(&value).is_some() {
        return Err(object_required());
    }
    let Value::Map(mut fields) = value else {
        return Err(object_required());
    };
    if fields.len() != kind.fields().len() {
        let article = if kind == Edge { "an" } else { "a" };
        return Err(AGEConversionError::invalid(format!(
            "typecast object is not {article} {name}"
        )));
    }
    for &attribute in kind.fields() {
        let field = attribute.name();
        let valid = match fields.get(field) {
            Some(Value::Str(_)) => attribute == super::EntityField::Label,
            Some(Value::Int(_)) => attribute.graph_id(),
            Some(value @ Value::Map(_)) => {
                attribute == super::EntityField::Properties && entity_kind(value).is_none()
            }
            _ => false,
        };
        if !valid {
            let article = if kind == Edge { "an " } else { "" };
            return Err(AGEConversionError::invalid(format!(
                "{name} typecast object has {article}invalid or missing {field}"
            )));
        }
    }
    fields.insert(super::AGTYPE_KIND_KEY.into(), Value::Str(name.into()));
    Ok(Value::Map(fields))
}
