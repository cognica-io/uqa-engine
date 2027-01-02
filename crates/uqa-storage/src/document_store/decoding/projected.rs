//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered document objects lend field names and unselected strings to projection.

use super::{
    invalid_json, legacy, read_error, text, Document, StorageBackendResult, StorageReadControl,
};
use uqa_core::{
    json::{decode_json_string, JSONReader, JSONToken},
    memory::{Budgeted, BudgetedSmallVec},
    Value,
};

pub(super) fn fields(
    input: &str,
    selected: &[&str],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<Budgeted<Document>>> {
    let mut memory = control.memory().empty_reservation();
    let mut result = Document::new();
    let supported = visit(input, selected, control, &mut |name, value| {
        memory.grow(size_of::<(String, Value)>())?;
        memory.grow(name.len())?;
        let (value, retained) = value.into_parts();
        memory.absorb(retained);
        result.insert(name.to_owned(), value);
        Ok(())
    })?;
    Ok(supported.then(|| Budgeted::new(result, memory)))
}

pub(super) fn string(
    encoded: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<Value>> {
    let (value, retained) = decode_json_string(encoded, control.memory(), control.cancellation())
        .map_err(read_error)?
        .into_parts();
    Ok(Budgeted::new(Value::Str(value), retained))
}

pub(super) fn visit(
    input: &str,
    selected: &[&str],
    control: &StorageReadControl,
    visitor: &mut dyn FnMut(&str, Budgeted<Value>) -> StorageBackendResult<()>,
) -> StorageBackendResult<bool> {
    let Some(members) = ordered_members(input, control, false)? else {
        return Ok(false);
    };
    for (name, range) in members.iter() {
        let name = *name;
        let encoded = &input.as_bytes()[range.clone()];
        control.check()?;
        let keep = selected.contains(&name);
        let value = match encoded.first() {
            Some(b'"') if !keep => continue,
            Some(b'"') => string(encoded, control)?,
            Some(b'n') => Budgeted::new(Value::Null, control.memory().empty_reservation()),
            Some(b't' | b'f') => Budgeted::new(
                Value::Bool(encoded[0] == b't'),
                control.memory().empty_reservation(),
            ),
            _ => {
                // Unselected numeric values still undergo their historical range conversion in field-name order.
                legacy::number(text(encoded)?, legacy::Mode::Legacy, control)?
            }
        };
        if keep {
            visitor(name, value)?;
        }
    }
    control.check()?;
    Ok(true)
}

/// Ordinary documents keep their members inline; wider ones charge a heap buffer.
pub type DocumentFieldRanges<'a> = BudgetedSmallVec<[(&'a str, std::ops::Range<usize>); 16]>;

/// Return the encoded value intervals of a document with ordered, unescaped
/// keys. Check numeric conversions and historical tags in every field before
/// allowing any interval to be decoded independently. Duplicate names and
/// root envelopes require the complete historical decoder.
pub fn validated_document_field_ranges<'a>(
    input: &'a str,
    control: &StorageReadControl,
) -> StorageBackendResult<Option<DocumentFieldRanges<'a>>> {
    let Some(members) = ordered_members(input, control, true)? else {
        return Ok(None);
    };
    for (_, range) in members.iter() {
        control.check()?;
        let token = &input[range.clone()];
        match token.as_bytes()[0] {
            b'-' | b'0'..=b'9' => {
                legacy::number(token, legacy::Mode::Legacy, control)?;
            }
            b'[' | b'{' => {
                legacy::single_value(token, control)?;
            }
            _ => {}
        }
    }
    Ok(Some(members))
}

fn ordered_members<'a>(
    input: &'a str,
    control: &StorageReadControl,
    allow_containers: bool,
) -> StorageBackendResult<Option<DocumentFieldRanges<'a>>> {
    let mut reader = JSONReader::new(input, control.memory(), control.cancellation())
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT);
    if !matches!(
        reader
            .next_event()
            .map_err(read_error)?
            .map(|event| event.token),
        Some(JSONToken::StartObject)
    ) {
        return Ok(None);
    }
    let mut members = DocumentFieldRanges::new(control.memory());
    let mut previous = None;
    loop {
        let event = reader
            .next_event()
            .map_err(read_error)?
            .ok_or_else(|| invalid_json("missing document object field"))?;
        if event.token == JSONToken::EndObject {
            break;
        }
        let JSONToken::Key(encoded) = event.token else {
            return Err(invalid_json("expected document object field"));
        };
        if encoded.contains(&b'\\') {
            return Ok(None);
        }
        let name = text(&encoded[1..encoded.len() - 1])?;
        if previous.is_some_and(|previous| previous >= name)
            || (previous.is_none()
                && uqa_core::json::JSONScalarProtocol::installed()
                    .kind(name)
                    .is_some())
        {
            return Ok(None);
        }
        let event = reader
            .next_event()
            .map_err(read_error)?
            .ok_or_else(|| invalid_json("missing document field value"))?;
        if !allow_containers
            && matches!(event.token, JSONToken::StartObject | JSONToken::StartArray)
        {
            return Ok(None);
        }
        let start = event.range.start;
        let value = super::spans::subtree(input.as_bytes(), &mut reader, &event)?;
        members.push((name, start..start + value.len()))?;
        previous = Some(name);
    }
    if reader.next_event().map_err(read_error)?.is_some() {
        return Err(invalid_json("trailing legacy JSON value"));
    }
    Ok(Some(members))
}

#[cfg(test)]
mod tests;
