//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Convert SQL values into the JSON carrier used by table and aggregate execution.

use crate::expr::composites::AnonymousFieldName;
use uqa_core::Value;

/// Enum carriers need catalog label output and are rejected rather than rendered from their storage key.
pub fn core_value_to_json(value: &Value) -> crate::error::Result<serde_json::Value> {
    Ok(match value {
        Value::Null => serde_json::Value::Null,
        Value::Void => serde_json::Value::String(String::new()),
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Int(i) => serde_json::Value::Number((*i).into()),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or_else(
            || {
                let label = if f.is_nan() {
                    "NaN"
                } else if f.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                serde_json::Value::String(label.to_string())
            },
            serde_json::Value::Number,
        ),
        Value::Decimal(d) => d
            .to_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(
                || serde_json::Value::String(d.to_sql_string()),
                serde_json::Value::Number,
            ),
        Value::Str(text) | Value::Json(text) | Value::JsonB(text) => super::json::parse_json(text)
            .unwrap_or_else(|_| serde_json::Value::String(text.clone())),
        Value::FixedChar(s) => serde_json::Value::String(s.trim_end_matches(' ').to_string()),
        Value::Bytes(bytes) => serde_json::Value::String(String::from_utf8_lossy(bytes).into()),
        Value::BitString(_) | Value::TupleIdentifier(_) | Value::LogSequenceNumber(_) => {
            serde_json::Value::String(super::value_to_string(value)?)
        }
        Value::Temporal(t) => serde_json::Value::String(t.to_sql_string()),
        Value::Extension(_) => return Err(crate::expr::missing_type_output()),
        Value::Enum(value) => return Err(super::catalog_output_required(value)),
        Value::Datum(value) => return core_value_to_json(&super::datums::read(value)?),
        Value::Array(array) => serde_json::Value::Array(
            array
                .elements()
                .iter()
                .map(core_value_to_json)
                .collect::<crate::error::Result<_>>()?,
        ),
        Value::LegacyVector(vector) => serde_json::Value::Array(
            vector
                .elements()
                .iter()
                .map(core_value_to_json)
                .collect::<crate::error::Result<_>>()?,
        ),
        Value::List(items) => serde_json::Value::Array(
            items
                .iter()
                .map(core_value_to_json)
                .collect::<crate::error::Result<_>>()?,
        ),
        Value::Row(values) => serde_json::Value::Object(
            values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    Ok((
                        AnonymousFieldName(index).to_string(),
                        core_value_to_json(value)?,
                    ))
                })
                .collect::<crate::error::Result<_>>()?,
        ),
        Value::Record(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(name, value)| Ok((name.clone(), core_value_to_json(value)?)))
                .collect::<crate::error::Result<_>>()?,
        ),
        Value::Map(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| Ok((k.clone(), core_value_to_json(v)?)))
                .collect::<crate::error::Result<_>>()?,
        ),
    })
}

pub fn value_to_text(value: &Value) -> crate::error::Result<String> {
    Ok(
        value_to_text_with_control(value, &uqa_core::memory::ProductionControl::uncontrolled())?
            .into_uncontrolled()
            .expect("ordinary carrier text"),
    )
}

pub fn value_to_text_with_control(
    value: &Value,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> crate::error::Result<uqa_core::memory::Produced<String>> {
    control.check()?;
    Ok(match value {
        Value::Null | Value::Void => control.copy_text("")?,
        Value::Extension(_) => return Err(crate::expr::missing_type_output()),
        Value::Enum(value) => return Err(super::catalog_output_required(value)),
        Value::Datum(value) => {
            return value_to_text_with_control(
                &*super::datums::read_with_control(value, control)?,
                control,
            )
        }
        Value::Bool(value) => control.format(format_args!("{value}"))?,
        Value::Int(value) => control.format(format_args!("{value}"))?,
        Value::Float(value) => control.format(format_args!("{value}"))?,
        Value::Decimal(value) => value.to_sql_string_with_control(control)?,
        Value::Str(value) | Value::Json(value) | Value::JsonB(value) => control.copy_text(value)?,
        Value::FixedChar(value) => control.copy_text(value.trim_end_matches(' '))?,
        Value::Bytes(value) => super::json::utf8_lossy_with_control(value, control)?,
        Value::BitString(value) => super::bit_string::output_with_control(value, control)?,
        Value::TupleIdentifier(value) => control.format(format_args!("{value}"))?,
        Value::LogSequenceNumber(value) => control.format(format_args!("{value}"))?,
        Value::Temporal(value) => value.to_sql_string_in_interval_style_with_control(
            super::temporal_interval_style(),
            control,
        )?,
        Value::Array(array) => {
            super::conversion::array_value_to_string_with_control(array, control)?
        }
        Value::List(_) | Value::Map(_) => {
            super::json::format_core_value_as_json_with_control(value, control)?
        }
        Value::Row(_) | Value::Record(_) | Value::LegacyVector(_) => {
            super::conversion::value_to_string_with_control(value, control)?
        }
    })
}
