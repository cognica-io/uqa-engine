//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A sparse, derived field directory for native document bodies. The original
//! document is the only MVCC record. The directory belongs to its current
//! physical row and is built again when that row is restored.

use rusqlite::{params, types::ValueRef, Connection};
use uqa_core::memory::{Budgeted, BudgetedVec};
use uqa_storage::{
    document_store::decoding::{
        validated_document_field_ranges, ProjectedDocumentFields, ProjectedFieldsBuilder,
    },
    mvcc::VersionError,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

use super::invalid;
use crate::{mvcc::PhysicalResult, read_control::reserve_bindings, SQLiteError};

pub(super) mod schema;

/// Keep each directory inside the document cursor's ordinary inline window.
pub(super) const INLINE_BODY_BYTES: u16 = 16 * 1024;
/// Avoid a second B-tree write for short records. The directory may never
/// exceed the source body, even for rows with many small fields.
pub(super) const MIN_BODY_BYTES: u16 = 1024;
/// A short token fits alongside its location without another `SQLite` seek.
/// This choice is part of the native mapping's on-disk encoding.
const INLINE_TOKEN_BYTES: usize = 32;
const CHECKSUM_BYTES: usize = size_of::<u32>();

fn checksum(bytes: &[u8], control: &StorageReadControl) -> StorageBackendResult<u32> {
    let mut hash = crc32fast::Hasher::new();
    for block in bytes.chunks(usize::from(INLINE_BODY_BYTES)) {
        control.check()?;
        hash.update(block);
    }
    Ok(hash.finalize())
}

/// The directory contains the source length, then each name, start and
/// length, followed by the short token or the checksum of its external
/// interval. A trailing checksum covers every descriptor and inline token.
fn encode(
    body: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<BudgetedVec<u8>>> {
    let Ok(text) = std::str::from_utf8(body) else {
        return Ok(None);
    };
    let Some(fields) = validated_document_field_ranges(text, control)? else {
        return Ok(None);
    };
    let limit = body.len().min(usize::from(INLINE_BODY_BYTES));
    let mut directory = BudgetedVec::new(control.memory());
    let Ok(length) = u32::try_from(body.len()) else {
        return Ok(None);
    };
    directory.extend_from_slice(&length.to_le_bytes())?;
    for (name, range) in fields.iter() {
        control.check()?;
        let token = &body[range.clone()];
        let Ok(name_len) = u16::try_from(name.len()) else {
            return Ok(None);
        };
        let inline = token.len() <= INLINE_TOKEN_BYTES;
        let payload = if inline { token.len() } else { CHECKSUM_BYTES };
        if directory.len()
            + size_of::<u16>()
            + name.len()
            + 2 * size_of::<u32>()
            + payload
            + CHECKSUM_BYTES
            >= limit
        {
            return Ok(None);
        }
        directory.extend_from_slice(&name_len.to_le_bytes())?;
        directory.extend_from_slice(name.as_bytes())?;
        directory.extend_from_slice(
            &u32::try_from(range.start)
                .expect("inside body")
                .to_le_bytes(),
        )?;
        directory.extend_from_slice(
            &u32::try_from(range.len())
                .expect("inside body")
                .to_le_bytes(),
        )?;
        if inline {
            directory.extend_from_slice(token)?;
        } else {
            directory.extend_from_slice(&checksum(token, control)?.to_le_bytes())?;
        }
    }
    let crc = checksum(&directory, control)?;
    directory.extend_from_slice(&crc.to_le_bytes())?;
    Ok(Some(directory))
}

/// Materialization and image restoration publish the evaluated body in the
/// same transaction. Invalid or unsupported inputs keep their original
/// read-time diagnostics. Lack of space for an optional directory leaves
/// the complete document readable under its original allowance.
pub(super) fn publish(
    connection: &Connection,
    table: ValueRef<'_>,
    id: ValueRef<'_>,
    value: ValueRef<'_>,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let ValueRef::Text(body) = value else {
        return Ok(());
    };
    if body.len() < usize::from(MIN_BODY_BYTES) {
        return Ok(());
    }
    let directory = match encode(body, control) {
        Ok(Some(directory)) => directory,
        Err(StorageBackendError::Cancelled(error)) => return Err(VersionError::from(error).into()),
        Ok(None)
        | Err(
            StorageBackendError::Memory(_)
            | StorageBackendError::Serde(_)
            | StorageBackendError::Other(_)
            | StorageBackendError::Json(_),
        ) => return Ok(()),
        Err(error) => return Err(VersionError::Storage(error).into()),
    };
    let table = table
        .as_str()
        .map_err(|_| invalid("invalid native document table"))?;
    let id = id
        .as_i64()
        .map_err(|_| invalid("invalid native document identity"))?;
    let _bindings = match reserve_bindings(control, &[table.as_bytes(), &directory]) {
        Err(SQLiteError::Memory(_)) => return Ok(()),
        result => result?,
    };
    connection
        .prepare_cached(
            "INSERT INTO _document_field_spans(table_name, doc_id, spans) VALUES(?1, ?2, ?3)",
        )?
        .execute(params![table, id, &*directory])?;
    Ok(())
}

pub(super) struct StoredFields<'a> {
    pub(super) connection: &'a Connection,
    pub(super) rowid: i64,
    pub(super) length: usize,
    pub(super) directory: &'a [u8],
}

fn damaged() -> SQLiteError {
    SQLiteError::StorageBackend("invalid native document field directory".into())
}

fn take<'a>(input: &mut &'a [u8], length: usize) -> crate::Result<&'a [u8]> {
    let (value, rest) = input.split_at_checked(length).ok_or_else(damaged)?;
    *input = rest;
    Ok(value)
}

fn word(input: &mut &[u8]) -> crate::Result<u32> {
    Ok(u32::from_le_bytes(
        take(input, size_of::<u32>())?.try_into().expect("word"),
    ))
}

impl StoredFields<'_> {
    /// The cursor pins the row and its directory together. Open a read-only
    /// incremental BLOB handle only if a selected field needs external bytes.
    fn project(
        &self,
        fields: &[&str],
        control: &StorageReadControl,
    ) -> crate::Result<Budgeted<ProjectedDocumentFields>> {
        control.check()?;
        let (mut input, mut trailer) = self
            .directory
            .split_at_checked(
                self.directory
                    .len()
                    .checked_sub(CHECKSUM_BYTES)
                    .ok_or_else(damaged)?,
            )
            .ok_or_else(damaged)?;
        if checksum(input, control)? != word(&mut trailer)?
            || word(&mut input)? as usize != self.length
        {
            return Err(damaged());
        }
        let mut output = ProjectedFieldsBuilder::new(fields, control)?;
        let mut previous = None;
        let mut end = 0;
        let mut blob = None;
        while !input.is_empty() {
            control.check()?;
            let name_len = u16::from_le_bytes(
                take(&mut input, size_of::<u16>())?
                    .try_into()
                    .expect("name length"),
            );
            let name = std::str::from_utf8(take(&mut input, usize::from(name_len))?)
                .map_err(|_| damaged())?;
            let start = word(&mut input)? as usize;
            let length = word(&mut input)? as usize;
            if previous.is_some_and(|prior| prior >= name) || start <= end || length == 0 {
                return Err(damaged());
            }
            previous = Some(name);
            end = start
                .checked_add(length)
                .filter(|end| *end < self.length)
                .ok_or_else(damaged)?;
            if length <= INLINE_TOKEN_BYTES {
                let value = take(&mut input, length)?;
                if fields.contains(&name) {
                    output.push_encoded(name, value)?;
                }
                continue;
            }
            let expected = word(&mut input)?;
            if !fields.contains(&name) {
                continue;
            }
            let _memory = control.memory().reserve(length)?;
            let mut value = vec![0; length];
            let handle = match &blob {
                Some(handle) => handle,
                None => blob.insert(self.connection.blob_open(
                    "main",
                    "_documents",
                    "body",
                    self.rowid,
                    true,
                )?),
            };
            if handle.len() != self.length {
                return Err(damaged());
            }
            let mut offset = start;
            let mut hash = crc32fast::Hasher::new();
            for part in value.chunks_mut(usize::from(INLINE_BODY_BYTES)) {
                control.check()?;
                handle.read_at_exact(part, offset)?;
                hash.update(part);
                offset += part.len();
            }
            if hash.finalize() != expected {
                return Err(damaged());
            }
            output.push_encoded(name, &value)?;
        }
        if let Some(blob) = blob {
            blob.close()?;
        }
        control.check()?;
        Ok(output.finish())
    }
}

/// The cursor selects the source of a projection after merging private
/// records and snapshot replacements. A directory only describes its own
/// physical row, never an overlay with the same document identity.
pub(crate) struct DocumentInput<'a> {
    pub(crate) id: i64,
    pub(crate) header: [ValueRef<'a>; 4],
    body: Body<'a>,
}

enum Body<'a> {
    Text(&'a [u8]),
    Stored(StoredFields<'a>),
}

impl<'a> DocumentInput<'a> {
    pub(crate) fn from_record(row: &[ValueRef<'a>]) -> crate::Result<Self> {
        let id = row[1]
            .as_i64()
            .map_err(|_| VersionError::InvalidEncoding("native document key must be integer"))?;
        let ValueRef::Text(body) = row[2] else {
            return Err(SQLiteError::StorageBackend(
                "native document body must be text".into(),
            ));
        };
        Ok(Self::text(id, [row[3], row[4], row[5], row[6]], body))
    }

    pub(super) fn text(id: i64, header: [ValueRef<'a>; 4], body: &'a [u8]) -> Self {
        Self {
            id,
            header,
            body: Body::Text(body),
        }
    }

    pub(super) fn stored(id: i64, header: [ValueRef<'a>; 4], fields: StoredFields<'a>) -> Self {
        Self {
            id,
            header,
            body: Body::Stored(fields),
        }
    }

    pub(crate) fn project(
        self,
        fields: &[&str],
        control: &StorageReadControl,
    ) -> crate::Result<Budgeted<ProjectedDocumentFields>> {
        match self.body {
            Body::Text(bytes) => {
                let text = std::str::from_utf8(bytes).map_err(|_| {
                    SQLiteError::StorageBackend("native document body must be text".into())
                })?;
                Ok(uqa_storage::document_store::decoding::decode_legacy_document_text_slots_budgeted(text, fields, control)?)
            }
            Body::Stored(row) => row.project(fields, control),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_and_requested_payload_damage_are_reported_before_delivery() {
        let control = StorageReadControl::with_limit(1 << 20);
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE _documents(body TEXT NOT NULL)")
            .unwrap();
        let body = |c: &str| format!(r#"{{"a":"{}","b":42}}"#, c.repeat(4096));
        let original = body("x");
        let directory = encode(original.as_bytes(), &control).unwrap().unwrap();
        connection
            .execute("INSERT INTO _documents(body) VALUES (?1)", [body("y")])
            .unwrap();
        let read = |directory: &[u8], field: &str| {
            StoredFields {
                connection: &connection,
                rowid: connection.last_insert_rowid(),
                length: original.len(),
                directory,
            }
            .project(&[field], &control)
        };
        assert!(read(&directory, "a")
            .unwrap_err()
            .to_string()
            .contains("invalid native document field directory"));
        for cut in [0, 1, CHECKSUM_BYTES, directory.len() - 1] {
            assert!(read(&directory[..cut], "b").is_err());
        }
        let mut altered = directory.to_vec();
        altered[CHECKSUM_BYTES] ^= 1;
        assert!(read(&altered, "b").is_err());
        drop(directory);
        assert_eq!(control.memory().used(), 0);
    }
}
