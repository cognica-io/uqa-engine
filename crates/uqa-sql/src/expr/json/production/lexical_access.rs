//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Textual JSON extraction retains the selected source bytes and borrows every unselected value.

use std::ops::Range;

use crate::{expr::conversion::value_to_string_with_control, SQLError};
use uqa_core::{
    json::{decode_json_string_with_control, JSONEvent, JSONReadError, JSONReader, JSONToken},
    memory::{Produced, ProductionControl},
    Value,
};

#[cfg(test)]
mod tests;

/// Inspect the document while validating all its tokens. Array length counts
/// immediate members only. A nested value consumes exactly one source span.
pub(super) fn inspect_document<'a>(
    text: &'a str,
    strings: uqa_core::json::JSONStringPolicy,
    control: &ProductionControl<'_>,
) -> Result<(JSONToken<'a>, usize), SQLError> {
    let mut reader = JSONReader::with_control(text, control)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT)
        .with_string_policy(strings);
    let root = next(&mut reader, text, control)?;
    let token = root.token;
    let mut length = 0;
    if token == JSONToken::StartArray {
        loop {
            let first = next(&mut reader, text, control)?;
            if first.token == JSONToken::EndArray {
                break;
            }
            value_range(&mut reader, first, text, control)?;
            length += 1;
        }
    } else {
        value_range(&mut reader, root, text, control)?;
    }
    finish(&mut reader, text, control)?;
    Ok((token, length))
}

/// Visit immediate fields in source order. The borrowed span retains the spelling,
/// whitespace and duplicate keys of a nested JSON value until the target type is known.
pub(super) fn visit_members<'a>(
    source: &'a str,
    strings: uqa_core::json::JSONStringPolicy,
    control: &ProductionControl<'_>,
    container: impl FnOnce(JSONToken<'a>) -> Result<JSONToken<'a>, SQLError>,
    mut visit: impl FnMut(Option<Produced<String>>, JSONToken<'a>, &'a str) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut reader = JSONReader::with_control(source, control)
        .with_string_policy(strings)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    let end = container(next(&mut reader, source, control)?.token)?;
    loop {
        let mut first = next(&mut reader, source, control)?;
        if first.token == end {
            break;
        }
        let key = if let JSONToken::Key(encoded) = first.token {
            let name = decode_json_string_with_control(encoded, control)
                .map_err(|e| read_error(e, source))?;
            first = next(&mut reader, source, control)?;
            Some(name)
        } else {
            None
        };
        let token = first.token;
        let span = value_range(&mut reader, first, source, control)?;
        visit(key, token, &source[span])?;
    }
    finish(&mut reader, source, control)
}

pub(super) fn finish(
    reader: &mut JSONReader<'_, '_>,
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    if reader
        .next_event()
        .map_err(|error| super::parsed::read_error(error, text, reader, control))?
        .is_some()
    {
        return Err(crate::expr::json_strip::invalid_json_input(text));
    }
    Ok(())
}

pub(super) fn extract<K: std::borrow::Borrow<Value>>(
    text: &str,
    keys: &[K],
    as_text: bool,
    array_index: Option<bool>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let mut reader = JSONReader::with_control(text, control)
        .with_string_policy(uqa_core::json::JSONStringPolicy::NulFreeText)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    let first = next(&mut reader, text, control)?;
    let scalar = !matches!(first.token, JSONToken::StartArray | JSONToken::StartObject);
    let mut selected = value_range(&mut reader, first, text, control)?;
    finish(&mut reader, text, control)?;
    // PostgreSQL's empty-path scalar callback retains the original prefix before its token.
    if scalar && keys.is_empty() {
        selected.start = 0;
    }
    for key in keys {
        let key = value_to_string_with_control(key.borrow(), control)?;
        let Some(child) = child_range(&text[selected.clone()], &key, array_index, control)? else {
            return super::inline(Value::Null, control);
        };
        selected = selected.start + child.start..selected.start + child.end;
    }
    render(&text[selected], as_text, control)
}

pub(super) fn render(
    source: &str,
    as_text: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    if as_text {
        let mut reader = JSONReader::with_control(source, control)
            .with_string_policy(uqa_core::json::JSONStringPolicy::NulFreeText);
        match next(&mut reader, source, control)?.token {
            JSONToken::Null => return super::inline(Value::Null, control),
            JSONToken::String(encoded) => {
                let decoded = decode_json_string_with_control(encoded, control)
                    .map_err(|error| read_error(error, source))?;
                return super::text_value(decoded, None, control);
            }
            _ => {}
        }
    }
    super::text_value(
        control.copy_text(source)?,
        (!as_text).then_some(false),
        control,
    )
}

fn child_range(
    text: &str,
    key: &str,
    array_index: Option<bool>,
    control: &ProductionControl<'_>,
) -> Result<Option<Range<usize>>, SQLError> {
    let mut reader = JSONReader::with_control(text, control)
        .with_string_policy(uqa_core::json::JSONStringPolicy::NulFreeText)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    let root = next(&mut reader, text, control)?;
    match root.token {
        JSONToken::StartObject if array_index != Some(true) => {
            let mut selected = None;
            loop {
                let event = next(&mut reader, text, control)?;
                if event.token == JSONToken::EndObject {
                    break;
                }
                let JSONToken::Key(encoded) = event.token else {
                    return Err(crate::expr::json_strip::invalid_json_input(text));
                };
                let name = decode_json_string_with_control(encoded, control)
                    .map_err(|error| read_error(error, text))?;
                let first = next(&mut reader, text, control)?;
                let range = value_range(&mut reader, first, text, control)?;
                if name.as_str() == key {
                    selected = Some(range);
                }
            }
            Ok(selected)
        }
        JSONToken::StartArray if array_index != Some(false) => {
            let Ok(index) = key.parse::<i64>() else {
                return Ok(None);
            };
            let mut count = 0_i64;
            let mut selected = None;
            loop {
                let event = next(&mut reader, text, control)?;
                if event.token == JSONToken::EndArray {
                    break;
                }
                let range = value_range(&mut reader, event, text, control)?;
                if count == index {
                    selected = Some(range);
                }
                count += 1;
            }
            if index < 0 {
                let normalized = count + index;
                if normalized >= 0 {
                    let key = control.format(format_args!("{normalized}"))?;
                    return child_range(text, &key, array_index, control);
                }
            }
            Ok(selected)
        }
        _ => Ok(None),
    }
}

pub(super) fn value_range(
    reader: &mut JSONReader<'_, '_>,
    first: JSONEvent<'_>,
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Range<usize>, SQLError> {
    let mut range = first.range;
    let mut depth = usize::from(matches!(
        first.token,
        JSONToken::StartArray | JSONToken::StartObject
    ));
    while depth != 0 {
        let event = next(reader, text, control)?;
        match event.token {
            JSONToken::StartArray | JSONToken::StartObject => depth += 1,
            JSONToken::EndArray | JSONToken::EndObject => depth -= 1,
            _ => {}
        }
        range.end = event.range.end;
    }
    Ok(range)
}

pub(super) fn next<'a>(
    reader: &mut JSONReader<'a, '_>,
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<JSONEvent<'a>, SQLError> {
    reader
        .next_event()
        .map_err(|error| super::parsed::read_error(error, text, reader, control))?
        .ok_or_else(|| crate::expr::json_strip::invalid_json_input(text))
}

pub(super) fn read_error(error: JSONReadError, text: &str) -> SQLError {
    match error {
        JSONReadError::Memory(error) => error.into(),
        JSONReadError::Cancelled(error) => error.into(),
        JSONReadError::InvalidJson | JSONReadError::Malformed { .. } => {
            crate::expr::json_strip::invalid_json_input(text)
        }
    }
}
