//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve source spans for JSON and use the canonical object order and member renderer for JSONB.

use super::{access, inline, input, lexical_access, text_value, writer, Node, Values};
use crate::{
    catalog::builtin_routines::{
        JSONFunction,
        JSONOperation::{ArrayLength, Each, Elements, Keys, TypeOf},
    },
    error::{Result, SQLError},
};
use uqa_core::{
    json::{decode_json_string_with_control, JSONReader, JSONStringPolicy, JSONToken},
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

pub(super) type Rows = Values<Produced<Vec<Value>>>;

pub(in crate::expr) fn inspect(
    function: JSONFunction,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if matches!(value, Value::Null) {
        return inline(Value::Null, control);
    }
    let converted;
    let text = match value {
        Value::Json(text) | Value::JsonB(text) | Value::Str(text) => text,
        _ => {
            converted = crate::expr::conversion::value_to_string_with_control(value, control)?;
            &*converted
        }
    };
    let strings = if function.binary() {
        JSONStringPolicy::NulFreeText
    } else {
        JSONStringPolicy::PreserveEscapes
    };
    let (root, length) = lexical_access::inspect_document(text, strings, control)?;
    match function.operation {
        TypeOf => {
            let name = match root {
                JSONToken::Null => "null",
                JSONToken::Bool(_) => "boolean",
                JSONToken::Number(_) => "number",
                JSONToken::String(_) => "string",
                JSONToken::StartArray => "array",
                JSONToken::StartObject => "object",
                _ => return Err(SQLError::Internal("invalid JSON root token".into())),
            };
            text_value(control.copy_text(name)?, None, control)
        }
        ArrayLength if root == JSONToken::StartArray => inline(
            Value::Int(i64::try_from(length).expect("JSON array length fits i64")),
            control,
        ),
        ArrayLength => Err(shape_error(function, root != JSONToken::StartObject)),
        _ => Err(SQLError::Internal("JSON set used as a scalar".into())),
    }
}

fn shape_error(function: JSONFunction, scalar: bool) -> SQLError {
    let name = function.entry.name;
    let shape = if scalar { "a scalar" } else { "a non-array" };
    let message = match function.operation {
        ArrayLength => format!("cannot get array length of {shape}"),
        Elements { .. } if function.binary() => format!(
            "cannot extract elements from {}",
            if scalar { "a scalar" } else { "an object" }
        ),
        Elements { .. } => format!("cannot call {name} on {shape}"),
        Each { .. } if function.binary() => format!("cannot call {name} on a non-object"),
        Each { .. } if scalar => "cannot deconstruct a scalar".into(),
        Each { .. } => "cannot deconstruct an array as an object".into(),
        Keys => format!(
            "cannot call {name} on {}",
            if scalar { "a scalar" } else { "an array" }
        ),
        TypeOf | crate::catalog::builtin_routines::JSONOperation::Path(_) => {
            unreachable!("invalid shape diagnostic")
        }
    };
    SQLError::Routine {
        sqlstate: "22023".into(),
        message,
    }
}

/// Retain each admitted row until its consumer takes ownership, including the last row of a partially consumed result.
pub fn json_member_rows(
    function: JSONFunction,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Produced<Vec<Value>>> + Send + 'static> {
    control.check()?;
    Ok(member_rows(function, value, control)?.into_owned_iter())
}

pub(super) fn member_rows(
    function: JSONFunction,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Rows> {
    let mut rows = Rows::new(control);
    if !matches!(value, Value::Null) {
        if function.binary() {
            binary_rows(&mut rows, function, &input(value, control)?, control)?;
        } else {
            let converted;
            let source = if let Value::Json(source) = value {
                source
            } else {
                converted = super::cast_json_value_with_control(value, false, control)?;
                let Value::Json(source) = &*converted else {
                    return Err(SQLError::Internal(
                        "JSON input conversion returned a different type".into(),
                    ));
                };
                source
            };
            lexical_rows(&mut rows, function, source, control)?;
        }
    }
    Ok(rows)
}

pub(super) fn push(
    rows: &mut Rows,
    key: Option<Produced<String>>,
    member: Option<Produced<Value>>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    let mut row = ProductionVec::new(*control);
    row.reserve(usize::from(key.is_some()) + usize::from(member.is_some()))?;
    if let Some(key) = key {
        row.push_produced(text_value(key, None, control)?)?;
    }
    if let Some(member) = member {
        row.push_produced(member)?;
    }
    rows.push(row.finish()?, control)?;
    Ok(())
}

fn binary_rows(
    rows: &mut Rows,
    function: JSONFunction,
    node: &Node,
    control: &ProductionControl<'_>,
) -> Result<()> {
    match (function.operation, node) {
        (Elements { text }, Node::Array(items)) => {
            for item in items.iter() {
                push(
                    rows,
                    None,
                    Some(access::render(item, text, true, control)?),
                    control,
                )?;
            }
        }
        (Each { .. } | Keys, Node::Object(fields)) => {
            let order = writer::ordered(fields, true, control)?;
            for (_, field) in &order.entries {
                let key = control.copy_text(&field.key)?;
                let member = if let Each { text } = function.operation {
                    Some(access::render(&field.value, text, true, control)?)
                } else {
                    None
                };
                push(rows, Some(key), member, control)?;
            }
        }
        _ => {
            return Err(shape_error(
                function,
                !matches!(node, Node::Array(_) | Node::Object(_)),
            ))
        }
    }
    Ok(())
}

fn lexical_rows(
    rows: &mut Rows,
    function: JSONFunction,
    source: &str,
    control: &ProductionControl<'_>,
) -> Result<()> {
    let strings = if matches!(function.operation, Elements { text: false }) {
        JSONStringPolicy::PreserveEscapes
    } else {
        JSONStringPolicy::NulFreeText
    };
    let mut reader = JSONReader::with_control(source, control)
        .with_string_policy(strings)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    let root = lexical_access::next(&mut reader, source, control)?;
    let end = match (function.operation, root.token) {
        (Elements { .. }, JSONToken::StartArray) => JSONToken::EndArray,
        (Each { .. } | Keys, JSONToken::StartObject) => JSONToken::EndObject,
        _ => {
            return Err(shape_error(
                function,
                !matches!(root.token, JSONToken::StartObject | JSONToken::StartArray),
            ))
        }
    };
    loop {
        let mut first = lexical_access::next(&mut reader, source, control)?;
        if first.token == end {
            break;
        }
        let key = if let JSONToken::Key(encoded) = first.token {
            let name = decode_json_string_with_control(encoded, control)
                .map_err(|e| lexical_access::read_error(e, source))?;
            first = lexical_access::next(&mut reader, source, control)?;
            Some(name)
        } else {
            None
        };
        let span = lexical_access::value_range(&mut reader, first, source, control)?;
        let member = match function.operation {
            Each { text } | Elements { text } => {
                Some(lexical_access::render(&source[span], text, control)?)
            }
            _ => None,
        };
        push(rows, key, member, control)?;
    }
    lexical_access::finish(&mut reader, source, control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::builtin_routines::json::{BINARY_EACH, EACH, ELEMENTS, ELEMENTS_TEXT};
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn object_members_keep_source_duplicates_or_canonical_binary_order() {
        let control = ProductionControl::uncontrolled();
        let data = Value::Str(r#"{"zz":1e2, "x":1.20,"x":"\u0061"}"#.into());
        let collect = |function| {
            json_member_rows(function, &data, &control)
                .unwrap()
                .map(|row| row.into_uncontrolled().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            collect(EACH),
            [
                vec![Value::Str("zz".into()), Value::Json("1e2".into())],
                vec![Value::Str("x".into()), Value::Json("1.20".into())],
                vec![Value::Str("x".into()), Value::Json(r#""\u0061""#.into())],
            ]
        );
        assert_eq!(
            collect(BINARY_EACH),
            [
                vec![Value::Str("x".into()), Value::JsonB(r#""a""#.into())],
                vec![Value::Str("zz".into()), Value::JsonB("100".into())],
            ]
        );
    }

    #[test]
    fn raw_and_text_members_only_decode_strings_and_nulls_for_text() {
        let data = Value::Json(r#"[null,"a\u0062",{"k":  42}]"#.into());
        let collect = |function| {
            json_member_rows(function, &data, &ProductionControl::uncontrolled())
                .unwrap()
                .flat_map(|row| row.into_uncontrolled().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            collect(ELEMENTS),
            [
                Value::Json("null".into()),
                Value::Json(r#""a\u0062""#.into()),
                Value::Json(r#"{"k":  42}"#.into())
            ]
        );
        assert_eq!(
            collect(ELEMENTS_TEXT),
            [
                Value::Null,
                Value::Str("ab".into()),
                Value::Str(r#"{"k":  42}"#.into())
            ]
        );
    }

    #[test]
    fn admitted_member_rows_release_output_on_early_drop_and_unwind() {
        let data = Value::Str(r#"{"x":[1,2],"z":"longer"}"#.into());
        for function in [EACH, BINARY_EACH] {
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let memory = MemoryBudget::new(1024 * 64);
            let control = ProductionControl::new(&memory, &original, &invoking);
            let mut rows = json_member_rows(function, &data, &control).unwrap();
            let row = rows.next().unwrap();
            drop(rows);
            assert!(row.reserved_bytes() > 0);
            assert_eq!(memory.used(), row.reserved_bytes());
            drop(row);
            assert_eq!(memory.used(), 0);
            let empty = MemoryBudget::new(0);
            let no_memory = ProductionControl::new(&empty, &original, &invoking);
            let error = json_member_rows(function, &data, &no_memory)
                .err()
                .expect("quota failure");
            assert_eq!(error.sqlstate(), Some("53200"));
            assert_eq!(empty.used(), 0);
            for first in [true, false] {
                let first_token = CancellationToken::new();
                let second_token = CancellationToken::new();
                if first {
                    first_token.cancel();
                } else {
                    second_token.cancel();
                }
                let cancelled = ProductionControl::new(&memory, &first_token, &second_token);
                let error = json_member_rows(function, &data, &cancelled)
                    .err()
                    .expect("cancelled");
                assert_eq!(error.sqlstate(), Some("57014"));
                assert_eq!(memory.used(), 0);
            }
        }
    }
}
