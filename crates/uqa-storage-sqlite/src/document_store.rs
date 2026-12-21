//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQLite-backed [`DocumentStore`].

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use uqa_core::{DecimalValue, DocId, TemporalValue, Value};

use crate::connection::{ManagedConnection, Result as SQLiteResult, SQLiteError};
use uqa_storage::backend::StorageBackendResult;
use uqa_storage::document_store::{Document, DocumentMetadata, DocumentStore, StoredDocument};

const DOCUMENT_BLOBS_TABLE: &str = "_document_blobs";
const BLOB_MARKER_TYPE: &str = "$uqa_type";
const BLOB_MARKER_VALUE: &str = "document_blob";
const BLOB_MARKER_FIELD: &str = "field";
const BLOB_MARKER_ENCODING: &str = "encoding";
const VALUE_BLOB_MARKER_VALUE: &str = "value_blob";
const VALUE_BLOB_F64_LIST: &str = "f64_list";
const VALUE_BLOB_F64_TENSOR: &str = "f64_tensor";
const VALUE_BLOB_TYPED_JSON: &str = "typed_json_v1";
const MIN_NUMERIC_BLOB_VALUES: usize = 32;
const DOC_ID_IN_CHUNK: usize = 256;

type EncodedDocument = (Document, Vec<(String, Vec<u8>)>);

mod batching;
mod blob;
mod controlled;
pub(crate) mod decoded_columns;
mod native;
mod store;
mod trait_impl;
mod typed_value;

pub(crate) use batching::document_id_from_sqlite;
use batching::{
    allocation_error, chunk_bind_values, doc_id_in_placeholders, read_doc_id, should_probe_doc_ids,
    sorted_unique_doc_ids, sqlite_doc_id,
};
use blob::{
    blob_marker, blob_marker_info, decode_json_field_value, delete_document_blob,
    hydrate_document_blobs, load_marked_document_blob, take_requested_field, upsert_document_blob,
    value_blob_marker,
};
use typed_value::{
    decode_legacy_document_body, decode_legacy_json_value, encode_document_blobs,
    encode_stored_value, StoredValue,
};

pub(crate) fn stored_metadata(
    xmin: rusqlite::types::ValueRef<'_>,
    location: rusqlite::types::ValueRef<'_>,
    command: rusqlite::types::ValueRef<'_>,
    root: rusqlite::types::ValueRef<'_>,
    table: &str,
    id: DocId,
) -> SQLiteResult<DocumentMetadata> {
    use rusqlite::types::ValueRef;
    use uqa_storage::TupleLocation;

    let header_number = |value: ValueRef<'_>, label: &str| {
        value
            .as_i64()
            .ok()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| {
                SQLiteError::StorageBackend(format!(
                    "document `{table}` row {id} has an out-of-range tuple {label}"
                ))
            })
    };
    let mut metadata = DocumentMetadata::default();
    if xmin != ValueRef::Null {
        metadata = DocumentMetadata::with_tuple_xmin(header_number(xmin, "xmin")?);
    }
    if command != ValueRef::Null {
        metadata = metadata.with_tuple_command_id(header_number(command, "command ID")?);
    }
    if location == ValueRef::Null && root == ValueRef::Null {
        return Ok(metadata);
    }
    let location = location
        .as_blob()
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .and_then(TupleLocation::from_le_bytes)
        .ok_or_else(|| {
            SQLiteError::StorageBackend(format!(
                "document `{table}` row {id} has an invalid tuple location"
            ))
        })?;
    let metadata = metadata.with_tuple_location(location);
    if root == ValueRef::Null {
        return Ok(metadata);
    }
    let offset = u16::try_from(header_number(root, "index root")?).map_err(|_| {
        SQLiteError::StorageBackend(format!(
            "document `{table}` row {id} has an out-of-range tuple index root"
        ))
    })?;
    metadata
        .with_index_root_offset(offset)
        .map_err(|e| SQLiteError::StorageBackend(e.to_string()))
}

#[derive(Clone)]
pub struct SQLiteDocumentStore {
    conn: ManagedConnection,
    table: uqa_storage::StorageName,
    retained: Option<Arc<crate::mvcc::native::NativeSnapshot>>,
}

#[cfg(test)]
mod tests;
