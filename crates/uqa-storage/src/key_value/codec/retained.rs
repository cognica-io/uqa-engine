//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Controlled document decoding preserves each durable format's value semantics and transfers its field lease to immutable readers.

use uqa_core::{
    json::{JSONReader, JSONToken},
    memory::Budgeted,
};

use super::{
    migrate_legacy_stored_document, Document, DocumentMetadata, DocumentRecord,
    StorageBackendResult, DOCUMENT_VALUE_V1_PREFIX,
};
use crate::{
    document_store::{
        decoding::{
            decode_legacy_document_fields_budgeted, decoder, invalid_json, read_error,
            spans::ContainerSpans, text,
        },
        RetainedDocumentFields, RetainedStoredDocument,
    },
    read_control::StorageReadControl,
};

pub(in crate::key_value) fn decode_retained_stored_document_value(
    bytes: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<RetainedStoredDocument> {
    control.check()?;
    let (fields, metadata) = if let Some(record) = DocumentRecord::read(bytes)? {
        let (fields, metadata) = current_fields(record.body, control)?;
        (fields, record.metadata(metadata))
    } else {
        let fields = if let Some(body) = bytes.strip_prefix(DOCUMENT_VALUE_V1_PREFIX) {
            decoder(control).fields(text(body)?).map_err(read_error)?
        } else {
            decode_legacy_document_fields_budgeted(bytes, control)?
        };
        migrate(fields)?
    };
    let fields = RetainedDocumentFields::from_budgeted(fields, control)?;
    control.check()?;
    Ok(RetainedStoredDocument::with_metadata(fields, metadata))
}

fn current_fields(
    input: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<(Budgeted<Document>, DocumentMetadata)> {
    let (fields, metadata) = current_field_input(input, control)?;
    let fields = decoder(control)
        .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT - 1)
        .fields(text(fields)?)
        .map_err(read_error)?;
    Ok((fields, metadata))
}

pub(super) fn current_field_input<'a>(
    input: &'a [u8],
    control: &StorageReadControl,
) -> StorageBackendResult<(&'a [u8], DocumentMetadata)> {
    let spans = ContainerSpans::read_envelope(input, control)?;
    let (fields, xmin, command) = match &spans {
        ContainerSpans::Object(members) => {
            let mut fields = None;
            let mut xmin = None;
            let mut command = None;
            for member in members.iter() {
                control.check()?;
                match member.name.as_str() {
                    "fields" if fields.replace(member.value).is_some() => {
                        return Err(invalid_json("duplicate document fields"));
                    }
                    "tuple_xmin" if xmin.replace(member.value).is_some() => {
                        return Err(invalid_json("duplicate document tuple_xmin"));
                    }
                    "tuple_command_id" if command.replace(member.value).is_some() => {
                        return Err(invalid_json("duplicate document tuple_command_id"));
                    }
                    // Unknown envelope fields are structurally validated by the shared reader without choosing a numeric or tagged-value representation.
                    _ => {}
                }
            }
            (
                fields.ok_or_else(|| invalid_json("missing document fields"))?,
                xmin,
                command,
            )
        }
        ContainerSpans::Array(values) if (2..=3).contains(&values.len()) => {
            (values[0], Some(values[1]), values.get(2).copied())
        }
        ContainerSpans::Array(_) => {
            return Err(invalid_json("invalid document record sequence length"));
        }
    };
    let number = |value: Option<&[u8]>| {
        value
            .map(|value| decode_metadata_number(value, control))
            .transpose()
            .map(Option::flatten)
    };
    let tuple_xmin = number(xmin)?;
    let metadata =
        tuple_xmin.map_or_else(DocumentMetadata::default, DocumentMetadata::with_tuple_xmin);
    let metadata = number(command)?.map_or(metadata, |id| metadata.with_tuple_command_id(id));
    Ok((fields, metadata))
}

fn decode_metadata_number(
    input: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<u32>> {
    let mut reader = JSONReader::from_slice(input, control.memory(), control.cancellation());
    let event = reader
        .next_event()
        .map_err(read_error)?
        .ok_or_else(|| invalid_json("missing tuple header value"))?;
    let value = match event.token {
        JSONToken::Null => None,
        JSONToken::Number(number) => Some(
            number
                .parse::<u32>()
                .map_err(|_| invalid_json("tuple header value is outside the u32 range"))?,
        ),
        _ => return Err(invalid_json("tuple header value is not an integer or null")),
    };
    if reader.next_event().map_err(read_error)?.is_some() {
        return Err(invalid_json("trailing tuple header value"));
    }
    Ok(value)
}

fn migrate(
    fields: Budgeted<Document>,
) -> StorageBackendResult<(Budgeted<Document>, DocumentMetadata)> {
    let (fields, memory) = fields.into_parts();
    let (fields, metadata) = migrate_legacy_stored_document(fields, true)?.into_parts();
    Ok((Budgeted::new(fields, memory), metadata))
}

#[cfg(test)]
mod tests;
