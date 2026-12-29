//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary value codecs and ordered key layout shared by key/value adapters.

use super::{
    BTreeMap, Deserialize, DocId, Document, Serialize, StorageBackendError, StorageBackendResult,
    Value, DOCUMENT_VALUE_V1_PREFIX, DOCUMENT_VALUE_V2_PREFIX, TAG_DOCUMENT, TAG_DOC_LENGTH,
    TAG_FIELD_STATS, TAG_POSTING, TAG_POSTING_CLUSTER_POSITIONS, TAG_POSTING_CLUSTER_SCORE,
    TAG_POSTING_DOCUMENT, TAG_REVERSE_POSTING, TAG_VECTOR,
};
use super::{DOCUMENT_VALUE_V3_PREFIX, DOCUMENT_VALUE_V4_PREFIX};
use crate::document_store::TupleScan;
use crate::document_store::{DocumentMetadata, StoredDocument, TupleLocation};

mod retained;
pub(super) use retained::decode_retained_stored_document_value;
mod positional;
pub(super) use positional::decode_stored_document_slots;

const LEGACY_SYSTEM_XMIN: &str = "\0uqa.system.xmin";
const LEGACY_USER_XMIN_MARKER: &str = "\0uqa.user.xmin";

#[derive(Serialize, Deserialize)]
struct StoredDocumentV2<Fields = Document> {
    fields: Fields,
    tuple_xmin: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tuple_command_id: Option<u32>,
}

struct DocumentRecord<'a> {
    body: &'a [u8],
    position: DocumentMetadata,
}

impl<'a> DocumentRecord<'a> {
    fn read(bytes: &'a [u8]) -> StorageBackendResult<Option<Self>> {
        let (record, root) = if let Some(record) = bytes.strip_prefix(DOCUMENT_VALUE_V4_PREFIX) {
            let (offset, record) = record
                .split_first_chunk()
                .ok_or_else(|| other_error("truncated document index root"))?;
            (Some(record), Some(u16::from_le_bytes(*offset)))
        } else {
            (bytes.strip_prefix(DOCUMENT_VALUE_V3_PREFIX), None)
        };
        if let Some(record) = record {
            let (address, body) = record
                .split_first_chunk()
                .ok_or_else(|| other_error("truncated document tuple location"))?;
            let location = TupleLocation::from_le_bytes(*address)
                .ok_or_else(|| other_error("invalid document tuple location"))?;
            let mut position = DocumentMetadata::default().with_tuple_location(location);
            if let Some(root) = root {
                position = position.with_index_root_offset(root)?;
            }
            Ok(Some(Self { body, position }))
        } else {
            Ok(bytes
                .strip_prefix(DOCUMENT_VALUE_V2_PREFIX)
                .map(|body| Self {
                    body,
                    position: DocumentMetadata::default(),
                }))
        }
    }

    fn metadata(&self, metadata: DocumentMetadata) -> DocumentMetadata {
        metadata.with_position_from(self.position)
    }
}

pub fn prefix_upper_bound(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut upper = prefix.to_vec();
    for index in (0..upper.len()).rev() {
        if upper[index] != u8::MAX {
            upper[index] += 1;
            upper.truncate(index + 1);
            return Some(upper);
        }
    }
    None
}

pub(super) fn other_error(message: impl Into<String>) -> StorageBackendError {
    StorageBackendError::Other(message.into())
}

pub(super) fn encode_value<T: Serialize>(value: &T) -> StorageBackendResult<Vec<u8>> {
    serde_json::to_vec(value).map_err(StorageBackendError::from)
}

pub(super) fn decode_value<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> StorageBackendResult<T> {
    serde_json::from_slice(bytes).map_err(StorageBackendError::from)
}

fn write_document_header(
    metadata: DocumentMetadata,
    mut write: impl FnMut(&[u8]) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    let Some(location) = metadata.tuple_location() else {
        return write(DOCUMENT_VALUE_V2_PREFIX);
    };
    if let Some(offset) = metadata.index_root_offset() {
        write(DOCUMENT_VALUE_V4_PREFIX)?;
        write(&offset.to_le_bytes())?;
    } else {
        write(DOCUMENT_VALUE_V3_PREFIX)?;
    }
    write(&location.to_le_bytes())
}

pub(super) enum MigratedRecord {
    Legacy,
    Present(DocumentMetadata),
    Replace(DocumentMetadata, uqa_core::memory::BudgetedVec<u8>),
}

/// A V2 record stores xmin and the command ID with the fields. The V3 body has the same layout.
pub(super) fn migrate_record(
    bytes: &[u8],
    cursor: Option<&mut crate::document_store::TupleLocationCursor>,
    control: &crate::read_control::StorageReadControl,
) -> StorageBackendResult<MigratedRecord> {
    let Some(record) = DocumentRecord::read(bytes)? else {
        return Ok(MigratedRecord::Legacy);
    };
    let Some(cursor) = cursor.filter(|_| record.position.tuple_location().is_none()) else {
        return Ok(MigratedRecord::Present(record.position));
    };
    let position = cursor.restore_metadata(record.position)?;
    let mut output = uqa_core::memory::BudgetedVec::new(control.memory());
    write_document_header(position, |chunk| Ok(output.extend_from_slice(chunk)?))?;
    output.extend_from_slice(record.body)?;
    Ok(MigratedRecord::Replace(position, output))
}

pub(crate) fn encode_stored_document_value(
    document: &StoredDocument,
) -> StorageBackendResult<Vec<u8>> {
    let mut encoded = Vec::new();
    write_document_header(document.metadata(), |chunk| {
        encoded.extend_from_slice(chunk);
        Ok(())
    })?;
    serde_json::to_writer(
        &mut encoded,
        &StoredDocumentV2 {
            fields: document.fields(),
            tuple_xmin: document.metadata().tuple_xmin(),
            tuple_command_id: document.metadata().tuple_command_id(),
        },
    )?;
    Ok(encoded)
}

/// Earlier record layouts did not carry a location. Reading a position
/// does not require decoding the document's fields or allocating a row.
pub(super) fn document_location(
    bytes: &[u8],
    scan: TupleScan,
) -> StorageBackendResult<Option<TupleLocation>> {
    Ok(DocumentRecord::read(bytes)?.and_then(|record| record.position.scan_location(scan)))
}

pub(super) fn document_metadata(
    bytes: &[u8],
    control: &crate::read_control::StorageReadControl,
) -> StorageBackendResult<DocumentMetadata> {
    if let Some(record) = DocumentRecord::read(bytes)? {
        let (_, metadata) = retained::current_field_input(record.body, control)?;
        return Ok(record.metadata(metadata));
    }
    // The oldest encoding kept system metadata inside the field map.
    Ok(decode_retained_stored_document_value(bytes, control)?.metadata())
}

pub(crate) fn decode_stored_document_value(bytes: &[u8]) -> StorageBackendResult<StoredDocument> {
    if let Some(record) = DocumentRecord::read(bytes)? {
        let stored: StoredDocumentV2 = decode_value(record.body)?;
        let metadata = stored
            .tuple_xmin
            .map_or_else(DocumentMetadata::default, DocumentMetadata::with_tuple_xmin);
        let metadata = stored
            .tuple_command_id
            .map_or(metadata, |id| metadata.with_tuple_command_id(id));
        return Ok(StoredDocument::with_metadata(
            stored.fields,
            record.metadata(metadata),
        ));
    }
    if let Some(body) = bytes.strip_prefix(DOCUMENT_VALUE_V1_PREFIX) {
        return decode_value(body).and_then(|fields| migrate_legacy_stored_document(fields, true));
    }
    decode_legacy_document_value(bytes)
        .and_then(|fields| migrate_legacy_stored_document(fields, true))
}

pub(super) fn decode_stored_document_value_for_migration(
    bytes: &[u8],
    preserve_public_xmin: bool,
) -> StorageBackendResult<StoredDocument> {
    if let Some(body) = bytes.strip_prefix(DOCUMENT_VALUE_V1_PREFIX) {
        return decode_value(body)
            .and_then(|fields| migrate_legacy_stored_document(fields, preserve_public_xmin));
    }
    decode_legacy_document_value(bytes)
        .and_then(|fields| migrate_legacy_stored_document(fields, preserve_public_xmin))
}

pub(super) fn document_value_is_current(bytes: &[u8]) -> bool {
    bytes.starts_with(DOCUMENT_VALUE_V2_PREFIX)
        || bytes.starts_with(DOCUMENT_VALUE_V3_PREFIX)
        || bytes.starts_with(DOCUMENT_VALUE_V4_PREFIX)
}

fn migrate_legacy_stored_document(
    mut fields: Document,
    preserve_public_xmin: bool,
) -> StorageBackendResult<StoredDocument> {
    let legacy_xmin = fields.remove(LEGACY_SYSTEM_XMIN);
    let user_xmin = fields
        .remove(LEGACY_USER_XMIN_MARKER)
        .is_some_and(|value| value == Value::Bool(true));
    let tuple_xmin = legacy_tuple_xmin(legacy_xmin.as_ref())?;
    if !user_xmin
        && !preserve_public_xmin
        && legacy_xmin
            .as_ref()
            .is_some_and(|legacy| fields.get("xmin") == Some(legacy))
    {
        fields.remove("xmin");
    }
    let metadata =
        tuple_xmin.map_or_else(DocumentMetadata::default, DocumentMetadata::with_tuple_xmin);
    Ok(StoredDocument::with_metadata(fields, metadata))
}

fn legacy_tuple_xmin(value: Option<&Value>) -> StorageBackendResult<Option<u32>> {
    Ok(match value {
        Some(Value::Int(value)) => Some(u32::try_from(*value).map_err(|_| {
            other_error(format!(
                "legacy tuple xmin {value} is outside the u32 range"
            ))
        })?),
        Some(_) => return Err(other_error("legacy tuple xmin is not an integer")),
        None => None,
    })
}

/// Decode the unversioned representation written before `Value::Bytes` gained
/// an explicit JSON tag. The historical decoder selected bytes for every
/// empty or byte-range integer array, including nested arrays.
pub(super) fn decode_legacy_document_value(bytes: &[u8]) -> StorageBackendResult<Document> {
    let serde_json::Value::Object(fields) = serde_json::from_slice(bytes)? else {
        return Err(other_error(
            "persisted KeyValue document is not a JSON object",
        ));
    };
    fields
        .into_iter()
        .map(|(field, value)| Ok((field, decode_legacy_json_value(value)?)))
        .collect()
}

pub(super) fn decode_legacy_json_value(value: serde_json::Value) -> StorageBackendResult<Value> {
    match value {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Bool(value) => Ok(Value::Bool(value)),
        serde_json::Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(Value::Int(value))
            } else if let Some(value) = value.as_u64() {
                Ok(i64::try_from(value).map_or(Value::Float(value as f64), Value::Int))
            } else if let Some(value) = value.as_f64() {
                Ok(Value::Float(value))
            } else {
                Err(other_error(
                    "persisted KeyValue document number is outside the supported numeric range",
                ))
            }
        }
        serde_json::Value::String(value) => Ok(Value::Str(value)),
        serde_json::Value::Array(values) => {
            let mut decoded = Vec::new();
            decoded.try_reserve_exact(values.len()).map_err(|error| {
                other_error(format!(
                    "cannot allocate legacy KeyValue document array: {error}"
                ))
            })?;
            for value in values {
                decoded.push(decode_legacy_json_value(value)?);
            }

            let mut bytes = Vec::new();
            bytes.try_reserve_exact(decoded.len()).map_err(|error| {
                other_error(format!(
                    "cannot allocate legacy KeyValue document byte array: {error}"
                ))
            })?;
            for value in &decoded {
                let Value::Int(value) = value else {
                    return Ok(Value::List(decoded));
                };
                let Ok(value) = u8::try_from(*value) else {
                    return Ok(Value::List(decoded));
                };
                bytes.push(value);
            }
            Ok(Value::Bytes(bytes))
        }
        serde_json::Value::Object(values) => {
            if values.contains_key("$uqa_type") {
                let tagged = serde_json::Value::Object(values.clone());
                let decoded = serde_json::from_value::<Value>(tagged)?;
                if !matches!(decoded, Value::Map(_)) {
                    return Ok(decoded);
                }
            }
            let mut decoded = BTreeMap::new();
            for (key, value) in values {
                decoded.insert(key, decode_legacy_json_value(value)?);
            }
            Ok(Value::Map(decoded))
        }
    }
}

pub(super) fn string_value(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

pub(super) fn decode_string(bytes: Vec<u8>) -> StorageBackendResult<String> {
    String::from_utf8(bytes).map_err(|err| other_error(format!("invalid utf-8 value: {err}")))
}

pub(super) fn key_with_tag(tag: u8) -> Vec<u8> {
    vec![tag]
}

pub(super) fn key_segment_length(len: usize) -> StorageBackendResult<u32> {
    len.try_into()
        .map_err(|_| other_error("KeyValue key segment exceeds the u32 on-disk format"))
}

pub(super) fn push_segment(key: &mut Vec<u8>, segment: &[u8]) -> StorageBackendResult<()> {
    let len = key_segment_length(segment.len())?;
    key.extend_from_slice(&len.to_be_bytes());
    key.extend_from_slice(segment);
    Ok(())
}

pub(super) fn push_str(key: &mut Vec<u8>, segment: &str) -> StorageBackendResult<()> {
    push_segment(key, segment.as_bytes())
}

/// Seek part of a length-prefixed string segment without changing its complete encoded length.
pub(super) fn single_str_key_prefix(
    tag: u8,
    prefix: &str,
    key_bytes: usize,
    budget: &uqa_core::memory::MemoryBudget,
) -> StorageBackendResult<uqa_core::memory::BudgetedVec<u8>> {
    tagged_str_key_prefix(&[tag], prefix, key_bytes, budget)
}

pub(super) fn tagged_str_key_prefix(
    tags: &[u8],
    prefix: &str,
    key_bytes: usize,
    budget: &uqa_core::memory::MemoryBudget,
) -> StorageBackendResult<uqa_core::memory::BudgetedVec<u8>> {
    let length = key_segment_length(key_bytes)?;
    let mut key = uqa_core::memory::BudgetedVec::new(budget);
    key.extend_from_slice(tags)?;
    key.extend_from_slice(&length.to_be_bytes())?;
    key.extend_from_slice(prefix.as_bytes())?;
    Ok(key)
}

pub(super) fn push_u64(key: &mut Vec<u8>, value: u64) {
    key.extend_from_slice(&value.to_be_bytes());
}

pub(super) fn read_segment_length(key: &[u8], offset: &mut usize) -> StorageBackendResult<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| other_error("KeyValue key offset overflow"))?;
    let len_bytes: [u8; 4] = key
        .get(*offset..end)
        .ok_or_else(|| other_error("truncated KeyValue key segment length"))?
        .try_into()
        .map_err(|_| other_error("invalid KeyValue key segment length"))?;
    *offset = end;
    Ok(u32::from_be_bytes(len_bytes))
}

pub(super) fn read_segment<'a>(
    key: &'a [u8],
    offset: &mut usize,
) -> StorageBackendResult<&'a [u8]> {
    let len = usize::try_from(read_segment_length(key, offset)?)
        .map_err(|_| other_error("KeyValue key segment length exceeds usize"))?;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| other_error("KeyValue key segment end overflow"))?;
    let segment = key
        .get(*offset..end)
        .ok_or_else(|| other_error("truncated KeyValue key segment"))?;
    *offset = end;
    Ok(segment)
}

pub(super) fn read_str(key: &[u8], offset: &mut usize) -> StorageBackendResult<String> {
    read_str_ref(key, offset).map(str::to_owned)
}

pub(super) fn read_str_ref<'a>(key: &'a [u8], offset: &mut usize) -> StorageBackendResult<&'a str> {
    let segment = read_segment(key, offset)?;
    std::str::from_utf8(segment)
        .map_err(|err| other_error(format!("invalid utf-8 key segment: {err}")))
}

pub(super) fn read_u64(key: &[u8], offset: &mut usize) -> StorageBackendResult<u64> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| other_error("KeyValue key offset overflow"))?;
    let bytes: [u8; 8] = key
        .get(*offset..end)
        .ok_or_else(|| other_error("truncated KeyValue u64 key segment"))?
        .try_into()
        .map_err(|_| other_error("invalid KeyValue u64 key segment"))?;
    *offset = end;
    Ok(u64::from_be_bytes(bytes))
}

pub(super) fn table_prefixed_key(tag: u8, table: &str) -> StorageBackendResult<Vec<u8>> {
    let mut key = key_with_tag(tag);
    push_str(&mut key, table)?;
    Ok(key)
}

pub(super) fn single_str_key(tag: u8, name: &str) -> StorageBackendResult<Vec<u8>> {
    let mut key = key_with_tag(tag);
    push_str(&mut key, name)?;
    Ok(key)
}

pub(super) fn string_key_with_control<'a>(
    tag: u8,
    segments: impl IntoIterator<Item = &'a str>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> StorageBackendResult<uqa_core::memory::Produced<Vec<u8>>> {
    let mut output = uqa_core::memory::ProductionVec::new(*control);
    output.push_copy(tag)?;
    for segment in segments {
        let len = key_segment_length(segment.len())?;
        output.extend_from_slice(&len.to_be_bytes())?;
        output.extend_from_slice(segment.as_bytes())?;
    }
    Ok(output.finish()?)
}

pub(super) fn u64_value(value: u64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub(super) fn decode_u64_value(bytes: &[u8]) -> StorageBackendResult<u64> {
    let array: [u8; 8] = bytes
        .try_into()
        .map_err(|_| other_error("invalid u64 KeyValue payload"))?;
    Ok(u64::from_be_bytes(array))
}

#[cfg(test)]
pub(super) fn positions_to_blob(positions: &[u32]) -> StorageBackendResult<Vec<u8>> {
    let capacity = positions
        .len()
        .checked_mul(std::mem::size_of::<u32>())
        .ok_or_else(|| other_error("posting-position payload size overflow"))?;
    let mut buf = Vec::with_capacity(capacity);
    for p in positions {
        buf.extend_from_slice(&p.to_le_bytes());
    }
    Ok(buf)
}

pub(super) fn blob_to_positions(blob: &[u8]) -> StorageBackendResult<Vec<u32>> {
    if !blob.len().is_multiple_of(4) {
        return Err(other_error("invalid posting positions KeyValue payload"));
    }
    Ok(blob
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

pub(super) fn vector_to_blob(v: &[f32]) -> StorageBackendResult<Vec<u8>> {
    let capacity = v
        .len()
        .checked_mul(std::mem::size_of::<f32>())
        .ok_or_else(|| other_error("vector payload size overflow"))?;
    let mut buf = Vec::with_capacity(capacity);
    for x in v {
        buf.extend_from_slice(&x.to_le_bytes());
    }
    Ok(buf)
}

pub(super) fn usize_to_u64(value: usize, context: &str) -> StorageBackendResult<u64> {
    u64::try_from(value).map_err(|_| other_error(format!("{context} exceeds u64")))
}

pub(super) fn validate_vector_ordinal_count(count: u64) -> StorageBackendResult<()> {
    if count > u64::from(u32::MAX) + 1 {
        return Err(other_error("vector ordinal exceeds u32 index format"));
    }
    Ok(())
}

pub(super) fn blob_to_vector(blob: &[u8]) -> StorageBackendResult<Vec<f32>> {
    if !blob.len().is_multiple_of(4) {
        return Err(other_error("invalid vector KeyValue payload"));
    }
    Ok(blob
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

pub(super) fn document_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_DOCUMENT, table)
}

pub(super) fn document_key_prefix_controlled(
    table: &str,
    control: &crate::read_control::StorageReadControl,
) -> StorageBackendResult<uqa_core::memory::BudgetedVec<u8>> {
    control.check()?;
    let length = key_segment_length(table.len())?;
    let mut key = uqa_core::memory::BudgetedVec::new(control.memory());
    key.reserve(
        table
            .len()
            .checked_add(5)
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?,
    )?;
    key.push(TAG_DOCUMENT)?;
    key.extend_from_slice(&length.to_be_bytes())?;
    for chunk in table.as_bytes().chunks(8192) {
        control.check()?;
        key.extend_from_slice(chunk)?;
    }
    control.check()?;
    Ok(key)
}

pub(super) fn document_key(table: &str, doc_id: DocId) -> StorageBackendResult<Vec<u8>> {
    let mut key = document_key_prefix(table)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn posting_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_POSTING, table)
}

pub(super) fn posting_field_prefix(table: &str, field: &str) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_key_prefix(table)?;
    push_str(&mut key, field)?;
    Ok(key)
}

#[cfg(test)]
pub(super) fn posting_term_prefix(
    table: &str,
    field: &str,
    term: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_field_prefix(table, field)?;
    push_str(&mut key, term)?;
    Ok(key)
}

#[cfg(test)]
pub(super) fn posting_key(
    table: &str,
    field: &str,
    term: &str,
    doc_id: DocId,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_term_prefix(table, field, term)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn posting_cluster_score_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_POSTING_CLUSTER_SCORE, table)
}

pub(super) fn posting_cluster_score_field_prefix(
    table: &str,
    field: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_score_key_prefix(table)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn posting_cluster_score_term_prefix(
    table: &str,
    field: &str,
    term: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_score_field_prefix(table, field)?;
    push_str(&mut key, term)?;
    Ok(key)
}

pub(super) fn posting_cluster_score_key(
    table: &str,
    field: &str,
    term: &str,
    cluster_id: u64,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_score_term_prefix(table, field, term)?;
    push_u64(&mut key, cluster_id);
    Ok(key)
}

pub(super) fn posting_cluster_positions_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_POSTING_CLUSTER_POSITIONS, table)
}

pub(super) fn posting_cluster_positions_field_prefix(
    table: &str,
    field: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_positions_key_prefix(table)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn posting_cluster_positions_term_prefix(
    table: &str,
    field: &str,
    term: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_positions_field_prefix(table, field)?;
    push_str(&mut key, term)?;
    Ok(key)
}

pub(super) fn posting_cluster_positions_key(
    table: &str,
    field: &str,
    term: &str,
    cluster_id: u64,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_cluster_positions_term_prefix(table, field, term)?;
    push_u64(&mut key, cluster_id);
    Ok(key)
}

pub(super) fn posting_document_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_POSTING_DOCUMENT, table)
}

pub(super) fn posting_document_doc_prefix(
    table: &str,
    doc_id: DocId,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_document_key_prefix(table)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn posting_document_key(
    table: &str,
    doc_id: DocId,
    field: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = posting_document_doc_prefix(table, doc_id)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn doc_length_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_DOC_LENGTH, table)
}

pub(super) fn doc_length_doc_prefix(table: &str, doc_id: DocId) -> StorageBackendResult<Vec<u8>> {
    let mut key = doc_length_key_prefix(table)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn doc_length_key(
    table: &str,
    doc_id: DocId,
    field: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = doc_length_doc_prefix(table, doc_id)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn field_stats_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_FIELD_STATS, table)
}

pub(super) fn field_stats_key(table: &str, field: &str) -> StorageBackendResult<Vec<u8>> {
    let mut key = field_stats_key_prefix(table)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn reverse_posting_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_REVERSE_POSTING, table)
}

pub(super) fn reverse_posting_doc_prefix(
    table: &str,
    doc_id: DocId,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = reverse_posting_key_prefix(table)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn reverse_posting_key(
    table: &str,
    doc_id: DocId,
    field: &str,
    term: &str,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = reverse_posting_doc_prefix(table, doc_id)?;
    push_str(&mut key, field)?;
    push_str(&mut key, term)?;
    Ok(key)
}

pub(super) fn namespaced(root: &[u8], canonical: &[u8]) -> Vec<u8> {
    let mut prefix = Vec::with_capacity(root.len() + canonical.len());
    prefix.extend_from_slice(root);
    prefix.extend_from_slice(canonical);
    prefix
}

pub(super) fn vector_address_len(field: &[u8]) -> crate::mvcc::VersionResult<usize> {
    if field.first() != Some(&TAG_VECTOR) {
        return Err(crate::mvcc::VersionError::InvalidEncoding(
            "vector field is not a canonical vector address",
        ));
    }
    let mut offset = 1;
    for _ in 0..2 {
        std::str::from_utf8(read_segment(field, &mut offset)?).map_err(|_| {
            crate::mvcc::VersionError::InvalidEncoding("invalid UTF-8 vector field")
        })?;
    }
    Ok(offset)
}

pub(super) fn vector_key_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    table_prefixed_key(TAG_VECTOR, table)
}

pub(super) fn vector_field_prefix(table: &str, field: &str) -> StorageBackendResult<Vec<u8>> {
    let mut key = vector_key_prefix(table)?;
    push_str(&mut key, field)?;
    Ok(key)
}

pub(super) fn vector_doc_prefix(
    table: &str,
    field: &str,
    doc_id: DocId,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = vector_field_prefix(table, field)?;
    push_u64(&mut key, doc_id);
    Ok(key)
}

pub(super) fn vector_key(
    table: &str,
    field: &str,
    doc_id: DocId,
    vector_ordinal: u32,
) -> StorageBackendResult<Vec<u8>> {
    let mut key = vector_doc_prefix(table, field, doc_id)?;
    push_u64(&mut key, u64::from(vector_ordinal));
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::prefix_upper_bound;

    #[test]
    fn tuple_positions_read_only_the_record_header_and_validate_its_address() {
        let location = uqa_core::TupleLocation::new(41, 2).unwrap();
        let mut header = super::DOCUMENT_VALUE_V3_PREFIX.to_vec();
        assert!(super::document_location(&header, super::TupleScan::Heap).is_err());
        header.extend_from_slice(&location.to_le_bytes());
        assert_eq!(
            super::document_location(&header, super::TupleScan::Heap).unwrap(),
            Some(location)
        );
        assert!(super::decode_stored_document_value(&header).is_err());
        assert_eq!(
            super::document_location(super::DOCUMENT_VALUE_V2_PREFIX, super::TupleScan::Heap)
                .unwrap(),
            None
        );
    }

    #[test]
    fn prefix_upper_bound_carries_and_truncates_trailing_max_bytes() {
        assert_eq!(prefix_upper_bound(b"abc"), Some(b"abd".to_vec()));
        assert_eq!(prefix_upper_bound(&[b'a', 0xff]), Some(vec![b'b']));
        assert_eq!(prefix_upper_bound(&[0xff, 0xff]), None);
        assert_eq!(prefix_upper_bound(&[]), None);
    }
}
