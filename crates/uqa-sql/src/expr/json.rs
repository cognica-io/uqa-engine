//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! JSON scalar-function helpers for the expression evaluator.

use crate::expr::composites::AnonymousFieldName;
use uqa_core::{DecimalValue, TemporalValue, Value};

use crate::error::{Result, SQLError};

use super::{hex_encode, out_of_range};

mod diagnostics;
mod production;
pub(crate) use production::decode_jsonpath_datum;
#[cfg(test)]
pub(super) use production::json_delete_with_control;
pub(super) use production::{
    append_agtype_json, compare_jsonb_datums_with_control, contains, decoded_json_string, evaluate,
    exists, format_core_value_as_json_with_control, format_value_as_json_with_control,
    json_concat_with_control, json_delete_values_with_control, json_extract_operator_with_control,
    json_path_function_with_control, quote_with_control, utf8_lossy_with_control, JSONBInput,
};
pub(crate) use production::{
    cast_json_value_with_control, decode_jsonb_datum_with_control, encode_jsonb_datum,
    encode_jsonb_datum_with_control,
};
pub(super) use production::{
    cast_path, encode_jsonpath_datum, hash_jsonb_with_control, inspect, path_positional,
    selected_scalar,
};
pub use production::{json_function_rows, json_member_rows, json_source_rows};

/// Quote borrowed UTF-8 with the native JSON string escaper, charging output and bounded scratch to the invoking allowance.
pub fn quote_json_string_with_control(
    text: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<String>> {
    production::quote_with_control(text, control)
}

pub(super) fn parse_json(s: &str) -> Result<serde_json::Value> {
    production::parse_json_value(s, uqa_core::json::JSONStringPolicy::NulFreeText)
}

/// Core containers can embed complete Unicode strings, including U+0000.
pub(super) fn parse_carrier(s: &str) -> Result<serde_json::Value> {
    production::parse_json_value(s, uqa_core::json::JSONStringPolicy::Unicode)
}

/// Render a parsed JSON value in `PostgreSQL`'s compact result format. JSONB
/// objects use `PostgreSQL`'s length-then-bytewise key ordering.
pub(super) fn format_json(value: &serde_json::Value, jsonb: bool) -> String {
    if !jsonb {
        return serde_json::to_string(value).expect("serializing a JSON value cannot fail");
    }
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => {
            let text = value.to_string();
            DecimalValue::parse(&text).map_or(text, |value| value.to_sql_string())
        }
        serde_json::Value::String(value) => serde_json::Value::String(value.clone()).to_string(),
        serde_json::Value::Array(values) => {
            let values = values
                .iter()
                .map(|value| format_json(value, true))
                .collect::<Vec<_>>();
            format!("[{}]", values.join(", "))
        }
        serde_json::Value::Object(values) => {
            let mut values = values.iter().collect::<Vec<_>>();
            values.sort_by(|(left, _), (right, _)| {
                left.len()
                    .cmp(&right.len())
                    .then_with(|| left.as_bytes().cmp(right.as_bytes()))
            });
            let values = values
                .into_iter()
                .map(|(key, value)| {
                    let key = serde_json::Value::String(key.clone()).to_string();
                    format!("{key}: {}", format_json(value, true))
                })
                .collect::<Vec<_>>();
            format!("{{{}}}", values.join(", "))
        }
    }
}

#[cfg(test)]
fn format_jsonb_pretty(value: &serde_json::Value) -> String {
    let Value::Str(text) =
        ordinary("jsonb_pretty", &[Value::Json(value.to_string())]).expect("valid parsed JSON")
    else {
        unreachable!("JSON pretty text")
    };
    text
}

pub(super) fn typed_json_value(value: &serde_json::Value, jsonb: bool) -> Result<Value> {
    if jsonb {
        validate_jsonb_numbers(value)?;
    }
    let text = format_json(value, jsonb);
    if jsonb {
        Ok(Value::JsonB(text))
    } else {
        Ok(Value::Json(text))
    }
}

fn validate_jsonb_numbers(value: &serde_json::Value) -> Result<()> {
    match value {
        serde_json::Value::Number(value) => DecimalValue::parse(&value.to_string())
            .map(|_| ())
            .ok_or_else(|| out_of_range("numeric")),
        serde_json::Value::Array(values) => values.iter().try_for_each(validate_jsonb_numbers),
        serde_json::Value::Object(values) => values.values().try_for_each(validate_jsonb_numbers),
        _ => Ok(()),
    }
}

/// Render an engine value as `PostgreSQL` JSON input text without losing the
/// lexical representation of values already typed as `json` or `jsonb`.
pub fn value_to_json_text(value: &Value) -> Result<String> {
    value_to_json_text_with_catalog(value, None)
}

/// Render admitted composite, array and enum values through the observing statement's catalog.
pub fn value_to_json_text_with_catalog(
    value: &Value,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<String> {
    container_text(value, catalog, false)
}

/// The optional line breaks of array and row output separate only the outer fields.
pub(super) fn container_text(
    value: &Value,
    catalog: Option<&dyn super::SQLValueCatalog>,
    pretty: bool,
) -> Result<String> {
    let separator = if pretty { ",\n " } else { "," };
    Ok(match value {
        Value::Null => "null".to_string(),
        Value::Void => "\"\"".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::Float(value) => match serde_json::Number::from_f64(*value) {
            Some(number) => number.to_string(),
            None if value.is_nan() => "\"NaN\"".to_string(),
            None if value.is_sign_positive() => "\"Infinity\"".to_string(),
            None => "\"-Infinity\"".to_string(),
        },
        Value::Decimal(value) => value.to_sql_string(),
        Value::Str(value) => serde_json::Value::String(value.clone()).to_string(),
        Value::FixedChar(value) => {
            serde_json::Value::String(value.trim_end_matches(' ').to_string()).to_string()
        }
        Value::Bytes(value) => {
            serde_json::Value::String(format!("0x{}", hex_encode(value))).to_string()
        }
        Value::Temporal(value) => {
            let rendered = super::conversion::temporal_json(
                value,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
            serde_json::Value::String(
                rendered
                    .into_uncontrolled()
                    .expect("ordinary timestamp JSON"),
            )
            .to_string()
        }
        Value::BitString(_) | Value::TupleIdentifier(_) | Value::LogSequenceNumber(_) => {
            serde_json::Value::String(super::value_to_string(value)?).to_string()
        }
        Value::Json(text) | Value::JsonB(text) => text.clone(),
        Value::Extension(_) | Value::Enum(_) => {
            serde_json::Value::String(scalar_key(value, catalog)?).to_string()
        }
        Value::Datum(datum) => {
            let control = uqa_core::memory::ProductionControl::uncontrolled();
            let value =
                super::datums::read_with_value_catalog_and_control(datum, catalog, &control)?;
            if pretty {
                return container_text(&value, catalog, pretty);
            }
            return typed_json_text(&value, Some(datum.type_oid()), catalog);
        }
        Value::LegacyVector(vector) => legacy_vector_json(vector).to_string(),
        Value::Array(array) => array_json_text(
            array.elements(),
            array.element_type_oid(),
            catalog,
            separator,
        )?,
        Value::List(values) => array_json_text(values, None, catalog, separator)?,
        Value::Row(values) => record_json_text(
            values.iter().enumerate().map(|(index, value)| {
                (
                    AnonymousFieldName(index).to_string(),
                    value,
                    values
                        .field_types()
                        .and_then(|types| types.get(index))
                        .map(|ty| ty.oid),
                )
            }),
            catalog,
            separator,
        )?,
        Value::Record(fields) => {
            let descriptor = fields
                .type_oid()
                .and_then(|oid| catalog.map(|catalog| (oid, catalog)))
                .map(|(oid, catalog)| catalog.value_composite_type(oid))
                .transpose()?
                .flatten();
            record_json_text(
                fields.iter().map(|(name, value)| {
                    let oid = descriptor
                        .as_ref()
                        .and_then(|descriptor| descriptor.attribute(name))
                        .map(|(_, attribute)| {
                            crate::catalog::type_metadata::pg_type_oid(&attribute.ty) as u32
                        });
                    (name.clone(), value, oid)
                }),
                catalog,
                separator,
            )?
        }
        Value::Map(values) => record_json_text(
            values.iter().map(|(key, value)| (key.clone(), value, None)),
            catalog,
            separator,
        )?,
    })
}

fn array_json_text(
    values: &[Value],
    oid: Option<u32>,
    catalog: Option<&dyn super::SQLValueCatalog>,
    separator: &str,
) -> Result<String> {
    let fields = values
        .iter()
        .map(|value| match value {
            Value::List(values) => array_json_text(values, oid, catalog, ","),
            value => typed_json_text(value, oid, catalog),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(format!("[{}]", fields.join(separator)))
}

fn legacy_vector_json(vector: &uqa_core::LegacyVectorValue) -> serde_json::Value {
    serde_json::Value::Array(
        vector
            .elements()
            .iter()
            .map(|value| {
                let Value::Int(value) = value else {
                    unreachable!("validated legacy vector element");
                };
                match vector.kind() {
                    uqa_core::LegacyVectorKind::SmallInteger => (*value).into(),
                    uqa_core::LegacyVectorKind::Oid => value.to_string().into(),
                }
            })
            .collect(),
    )
}

fn record_json_text<'a>(
    fields: impl IntoIterator<Item = (String, &'a Value, Option<u32>)>,
    catalog: Option<&dyn super::SQLValueCatalog>,
    separator: &str,
) -> Result<String> {
    let fields = fields
        .into_iter()
        .map(|(name, value, oid)| {
            let name = serde_json::Value::String(name).to_string();
            Ok(format!("{name}:{}", typed_json_text(value, oid, catalog)?))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(format!("{{{}}}", fields.join(separator)))
}

fn typed_json_text(
    value: &Value,
    oid: Option<u32>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<String> {
    if let Value::Float(value) = value {
        if value.is_finite() {
            let resolved = oid
                .filter(|oid| !matches!(oid, 700 | 701))
                .and_then(|oid| catalog.map(|catalog| (oid, catalog)))
                .map(|(oid, catalog)| catalog.value_type_by_oid(oid))
                .transpose()?
                .flatten();
            let mut base = resolved.as_ref();
            while let Some(crate::ColumnType::Domain { base: inner, .. }) = base {
                base = Some(inner);
            }
            if oid == Some(700) || matches!(base, Some(crate::ColumnType::Real)) {
                return Ok(super::format_real(*value as f32));
            }
        }
    }
    value_to_json_text_with_catalog(value, catalog)
}

pub(super) fn json_build_array_value(
    args: &[Value],
    jsonb: bool,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Value> {
    let text = format!(
        "[{}]",
        args.iter()
            .map(|value| value_to_json_text_with_catalog(value, catalog))
            .collect::<Result<Vec<_>>>()?
            .join(", ")
    );
    if jsonb {
        typed_json_value(&parse_json(&text)?, true)
    } else {
        Ok(Value::Json(text))
    }
}

/// JSON object keys must be scalar SQL datums, including when an array-shaped catalog vector has a distinct runtime carrier. Each constructor retains its own NULL-key diagnostic.
pub fn validate_json_object_key_type(value: &Value) -> Result<()> {
    validate_json_object_key_type_with_catalog(value, None)
}

pub fn validate_json_object_key_type_with_catalog(
    value: &Value,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<()> {
    let physical_container = if let Value::Datum(datum) = value {
        let oid = datum.type_oid();
        let ty = catalog
            .map(|catalog| catalog.value_type_by_oid(oid))
            .transpose()?
            .flatten();
        let mut ty = ty.as_ref();
        while let Some(crate::ColumnType::Domain { base, .. }) = ty {
            ty = Some(base);
        }
        matches!(oid, 22 | 30 | 114 | 2249 | 3802)
            || crate::catalog::type_metadata::builtin_array_element(oid).is_some()
            || matches!(
                ty,
                Some(
                    crate::ColumnType::Array(_)
                        | crate::ColumnType::Composite(_)
                        | crate::ColumnType::Record
                        | crate::ColumnType::JSON
                        | crate::ColumnType::JSONB
                )
            )
    } else {
        false
    };
    if physical_container
        || matches!(
            value,
            Value::Array(_)
                | Value::LegacyVector(_)
                | Value::List(_)
                | Value::Row(_)
                | Value::Record(_)
                | Value::Map(_)
                | Value::Json(_)
                | Value::JsonB(_)
        )
    {
        return Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: "key value must be scalar, not array, composite, or json".into(),
        });
    }
    Ok(())
}

fn scalar_key(value: &Value, catalog: Option<&dyn super::SQLValueCatalog>) -> Result<String> {
    scalar_key_with_control(
        value,
        catalog,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|text| text.into_uncontrolled().expect("ordinary JSON key output"))
}

pub(super) fn scalar_key_with_control(
    value: &Value,
    catalog: Option<&dyn super::SQLValueCatalog>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<String>> {
    match value {
        Value::Datum(datum) => {
            let decoded =
                super::datums::read_with_value_catalog_and_control(datum, catalog, control)?;
            scalar_key_with_control(&decoded, catalog, control)
        }
        Value::Extension(value) => catalog
            .ok_or_else(super::missing_type_output)?
            .extension_output(value, control),
        Value::Enum(value) => super::enums::enum_label_text_with_control(catalog, value, control),
        _ => super::value_to_string_with_control(value, control),
    }
}

pub(super) fn json_build_object_value(
    args: &[Value],
    jsonb: bool,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Value> {
    let function = if jsonb {
        "jsonb_build_object()"
    } else {
        "json_build_object()"
    };
    if !args.len().is_multiple_of(2) {
        return Err(SQLError::Diagnostic {
            sqlstate: "22023".into(),
            message: "argument list must have even number of elements".into(),
            detail: None,
            hint: Some(format!(
                "The arguments of {function} must consist of alternating keys and values."
            )),
        });
    }
    let mut fields = Vec::with_capacity(args.len() / 2);
    for (index, pair) in args.as_chunks::<2>().0.iter().enumerate() {
        if matches!(pair[0], Value::Null) {
            return Err(if jsonb {
                SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!("argument {}: key must not be null", index * 2 + 1),
                }
            } else {
                SQLError::Routine {
                    sqlstate: "22004".into(),
                    message: "null value not allowed for object key".into(),
                }
            });
        }
        validate_json_object_key_type_with_catalog(&pair[0], catalog)?;
        let key = serde_json::Value::String(scalar_key(&pair[0], catalog)?).to_string();
        fields.push(format!(
            "{key} : {}",
            value_to_json_text_with_catalog(&pair[1], catalog)?
        ));
    }
    let text = format!("{{{}}}", fields.join(", "));
    if jsonb {
        typed_json_value(&parse_json(&text)?, true)
    } else {
        Ok(Value::Json(text))
    }
}

#[cfg(test)]
pub(super) fn value_to_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Datum(datum) => {
            value_to_json(&super::datums::read(datum).expect("test datum output"))
        }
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
        Value::Decimal(d) => {
            if d.is_nan() || d.is_infinite() {
                serde_json::Value::String(d.to_sql_string())
            } else {
                d.to_sql_string()
                    .parse::<serde_json::Number>()
                    .map(serde_json::Value::Number)
                    .unwrap_or_else(|_| serde_json::Value::String(d.to_sql_string()))
            }
        }
        Value::Str(s) => serde_json::Value::String(s.clone()),
        Value::FixedChar(s) => serde_json::Value::String(s.trim_end_matches(' ').to_string()),
        Value::Bytes(b) => serde_json::Value::String(format!("0x{}", hex_encode(b))),
        Value::BitString(_) | Value::TupleIdentifier(_) | Value::LogSequenceNumber(_) => {
            serde_json::Value::String(super::value_to_string(v).expect("test bit-string output"))
        }
        Value::Temporal(t) => serde_json::Value::String(
            super::conversion::temporal_json(
                t,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )
            .expect("test JSON timestamp output")
            .into_uncontrolled()
            .expect("ordinary JSON timestamp"),
        ),
        Value::Json(text) | Value::JsonB(text) => {
            parse_json(text).unwrap_or_else(|_| serde_json::Value::String(text.clone()))
        }
        Value::LegacyVector(vector) => legacy_vector_json(vector),
        Value::Array(array) => {
            serde_json::Value::Array(array.elements().iter().map(value_to_json).collect())
        }
        Value::List(items) => serde_json::Value::Array(items.iter().map(value_to_json).collect()),
        Value::Row(values) => serde_json::Value::Object(
            values
                .iter()
                .enumerate()
                .map(|(index, value)| (AnonymousFieldName(index).to_string(), value_to_json(value)))
                .collect(),
        ),
        Value::Record(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value_to_json(value)))
                .collect(),
        ),
        Value::Map(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map {
                obj.insert(k.clone(), value_to_json(v));
            }
            serde_json::Value::Object(obj)
        }
        Value::Extension(_) | Value::Enum(_) => {
            panic!("JSON reference conversion requires a catalog for {v:?}")
        }
    }
}

#[allow(dead_code)]
pub(super) fn json_to_value(json: &serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if let Some(d) = DecimalValue::parse(&n.to_string()) {
                Value::Decimal(d)
            } else if let Some(f) = n.as_f64() {
                Value::Float(f)
            } else {
                Value::Null
            }
        }
        serde_json::Value::String(s) => Value::Str(s.clone()),
        serde_json::Value::Array(arr) => Value::List(arr.iter().map(json_to_value).collect()),
        serde_json::Value::Object(obj) => {
            if let Ok(temporal) =
                serde_json::from_value::<TemporalValue>(serde_json::Value::Object(obj.clone()))
            {
                return Value::Temporal(temporal);
            }
            let mut map = std::collections::BTreeMap::new();
            for (k, v) in obj {
                map.insert(k.clone(), json_to_value(v));
            }
            Value::Map(map)
        }
    }
}

#[cfg(test)]
fn ordinary(name: &str, args: &[Value]) -> Result<Value> {
    Ok(production::evaluate(
        name,
        args,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("known JSON builtin")?
    .into_uncontrolled()
    .expect("ordinary JSON has no lease"))
}

fn json_array_index(len: usize, key: &str) -> Option<usize> {
    let index = key.parse::<i64>().ok()?;
    let normalized = if index < 0 { len as i64 + index } else { index };
    usize::try_from(normalized).ok().filter(|idx| *idx < len)
}

fn json_insert_index(len: usize, key: &str, insert_after: bool) -> Option<usize> {
    let raw = key.parse::<i64>().ok()?;
    let len_i64 = len as i64;
    let index = if raw >= 0 {
        if raw >= len_i64 {
            len_i64
        } else if insert_after {
            raw + 1
        } else {
            raw
        }
    } else {
        let normalized = len_i64 + raw;
        if normalized < 0 {
            0
        } else if insert_after {
            normalized + 1
        } else {
            normalized
        }
    };
    usize::try_from(index.clamp(0, len_i64)).ok()
}

#[cfg(test)]
mod pretty_tests {
    use super::{format_jsonb_pretty, parse_json, typed_json_value, DecimalValue};

    #[test]
    fn jsonb_pretty_uses_postgresql_layout_and_key_order() {
        let value = parse_json(r#"{"zz":1,"b":[],"aa":{"long":3,"x":2}}"#).unwrap();
        assert_eq!(
            format_jsonb_pretty(&value),
            "{\n    \"b\": [\n    ],\n    \"aa\": {\n        \"x\": 2,\n        \"long\": 3\n    },\n    \"zz\": 1\n}"
        );
        assert_eq!(format_jsonb_pretty(&parse_json("[]").unwrap()), "[\n]");
        assert_eq!(format_jsonb_pretty(&parse_json("{}").unwrap()), "{\n}");
        assert_eq!(
            format_jsonb_pretty(&parse_json("1e-1000").unwrap()),
            DecimalValue::parse("1e-1000").unwrap().to_sql_string()
        );
        assert_eq!(format_jsonb_pretty(&parse_json("1.00").unwrap()), "1.00");
        assert_eq!(format_jsonb_pretty(&parse_json("-0").unwrap()), "0");
    }

    #[test]
    fn jsonb_rejects_numbers_outside_postgresql_numeric_range() {
        let maximum = parse_json("1e131071").unwrap();
        assert!(typed_json_value(&maximum, true).is_ok());

        for text in ["1e131072", "1e-16384", "[1e131072]", r#"{"n":1e131072}"#] {
            let error = typed_json_value(&parse_json(text).unwrap(), true).unwrap_err();
            assert_eq!(error.sqlstate(), Some("22003"));
        }

        assert!(typed_json_value(&parse_json("1e200000").unwrap(), false).is_ok());
        assert!(typed_json_value(&parse_json("0e200000").unwrap(), true).is_ok());
    }
}
