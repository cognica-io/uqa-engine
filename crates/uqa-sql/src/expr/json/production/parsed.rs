//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{normalize_fields, Field, Node, Values};
use crate::error::Result;
use uqa_core::json::{
    copy_json_number_with_control, decode_json_string_with_control, JsonReadError, JsonReader,
    JsonToken,
};
use uqa_core::memory::ProductionControl;

pub(super) fn parse(text: &str, control: &ProductionControl<'_>) -> Result<Node> {
    let mut reader = JsonReader::with_control(text, control)
        .with_string_policy(uqa_core::json::JSONStringPolicy::NulFreeText)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    parse_node(&mut reader, control).map_err(|error| read_error(error, text, &reader, control))
}

pub(super) fn read_error(
    error: JsonReadError,
    text: &str,
    reader: &JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> crate::SQLError {
    match error {
        JsonReadError::InvalidJson | JsonReadError::Malformed { .. } => {
            super::super::diagnostics::invalid_input(text, reader, control)
        }
        JsonReadError::Memory(error) => error.into(),
        JsonReadError::Cancelled(error) => error.into(),
    }
}

pub(in crate::expr::json) fn parse_json_value(text: &str) -> Result<serde_json::Value> {
    let node = parse(text, &ProductionControl::uncontrolled())?;
    into_json_value(node).map_err(|_| crate::expr::json_strip::invalid_json_input(text))
}

fn into_json_value(node: Node) -> serde_json::Result<serde_json::Value> {
    use serde_json::Value;
    Ok(match node {
        Node::Null => Value::Null,
        Node::Bool(value) => Value::Bool(value),
        Node::Number(text) => Value::Number(text.parse()?),
        Node::String(text) => Value::String(text.into_parts().0),
        Node::Array(values) => Value::Array(
            values
                .into_owned_iter()
                .map(into_json_value)
                .collect::<serde_json::Result<_>>()?,
        ),
        Node::Object(fields) => Value::Object(
            fields
                .into_owned_iter()
                .map(|field| Ok((field.key.into_parts().0, into_json_value(field.value)?)))
                .collect::<serde_json::Result<_>>()?,
        ),
    })
}

pub(super) fn parse_optional(text: &str, control: &ProductionControl<'_>) -> Result<Option<Node>> {
    match parse(text, control) {
        Ok(node) => Ok(Some(node)),
        Err(error) if error.sqlstate() == Some("22P02") => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse_node(
    reader: &mut JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> std::result::Result<Node, JsonReadError> {
    let token = reader
        .next_event()?
        .ok_or(JsonReadError::InvalidJson)?
        .token;
    let node = consume(reader, token, control)?;
    if reader.next_event()?.is_some() {
        return Err(JsonReadError::InvalidJson);
    }
    Ok(node)
}

fn consume(
    reader: &mut JsonReader<'_, '_>,
    token: JsonToken<'_>,
    control: &ProductionControl<'_>,
) -> std::result::Result<Node, JsonReadError> {
    control.check()?;
    Ok(match token {
        JsonToken::Null => Node::Null,
        JsonToken::Bool(value) => Node::Bool(value),
        JsonToken::Number(text) => Node::Number(copy_json_number_with_control(text, control)?),
        JsonToken::String(text) => Node::String(decode_json_string_with_control(text, control)?),
        JsonToken::StartArray => {
            let mut values = Values::new(control);
            loop {
                let token = reader
                    .next_event()?
                    .ok_or(JsonReadError::InvalidJson)?
                    .token;
                if token == JsonToken::EndArray {
                    break;
                }
                values.push(consume(reader, token, control)?, control)?;
            }
            Node::Array(values)
        }
        JsonToken::StartObject => object(reader, control)?,
        _ => return Err(JsonReadError::InvalidJson),
    })
}

fn object(
    reader: &mut JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> std::result::Result<Node, JsonReadError> {
    let mut values = Values::new(control);
    loop {
        let token = reader
            .next_event()?
            .ok_or(JsonReadError::InvalidJson)?
            .token;
        if token == JsonToken::EndObject {
            break;
        }
        let JsonToken::Key(key) = token else {
            return Err(JsonReadError::InvalidJson);
        };
        let key = decode_json_string_with_control(key, control)?;
        let token = reader
            .next_event()?
            .ok_or(JsonReadError::InvalidJson)?
            .token;
        let value = consume(reader, token, control)?;
        values.push(
            Field {
                key,
                value,
                ordinal: values.len(),
            },
            control,
        )?;
    }
    normalize_fields(&mut values, control)?;
    Ok(Node::Object(values))
}
