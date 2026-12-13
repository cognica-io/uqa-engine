//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable identity shared by prepared writes, recovery and lock reporting.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// `PostgreSQL`'s `GIDSIZE` includes the trailing zero byte.
pub const GID_SIZE: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedTransaction {
    pub transaction: NonZeroU32,
    pub global_id: String,
    /// Unix microseconds when the transaction entered its prepared state.
    pub prepared_at: i64,
    pub owner: u32,
    pub database: u32,
}

/// The provider-independent contents of a sealed, fully evaluated MVCC
/// transaction. A missing replacement is a tombstone. No SQL is re-executed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordSet {
    pub(crate) database: [u8; 16],
    pub(crate) replacements: Vec<Replacement>,
    pub(crate) requirements: Vec<Condition>,
    #[serde(skip)]
    pub(crate) _memory: Option<uqa_core::memory::MemoryReservation>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Condition {
    pub key: Vec<u8>,
    pub predecessor: Predecessor,
}

/// A backup exports live records with their original revisions. A deletion
/// has a revision only in the history where it was recorded.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Predecessor {
    Absent,
    Live(u64),
    Deleted(u64),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Replacement {
    Conditional {
        condition: Condition,
        value: Option<Vec<u8>>,
    },
    /// Independent data writers advance this immutable marker. A structural
    /// fence remains a conditional write, even for the same physical key.
    Marker { key: Vec<u8>, value: Vec<u8> },
}

/// A provider exports evaluated private state and imports it into a fresh
/// transaction, where its publication and removal of the prepared record
/// share the same atomic commit.
pub trait TwoPhaseSession: Send + Sync {
    fn capture_prepared_records(&self) -> crate::StorageBackendResult<RecordSet>;
    fn stage_prepared_records(&self, records: &RecordSet) -> crate::StorageBackendResult<()>;
}

/// Physical rows held by the memory store use the same versioned tuple codec
/// as persisted rows. The tuple location and inserting XID survive publication.
#[derive(Debug, Serialize, Deserialize)]
pub struct TupleImage(Vec<u8>);
impl TupleImage {
    pub fn capture(row: &crate::StoredDocument) -> crate::StorageBackendResult<Self> {
        crate::key_value::codec::encode_stored_document_value(row).map(Self)
    }
    pub fn decode(&self) -> crate::StorageBackendResult<crate::StoredDocument> {
        crate::key_value::codec::decode_stored_document_value(&self.0)
    }
}

const PREFIX: &str = "prepared_transaction:";
fn key(gid: &str) -> String {
    format!("{PREFIX}{gid}")
}

use crate::{CatalogFacade, StorageBackendError, StorageBackendResult};
use std::sync::Arc;

const SIGNATURE: u64 = u64::from_le_bytes(*b"UQATPC01");
type Records = crate::catalog::encoded::EncodedCatalog<SIGNATURE>;

/// The immutable journal is independent of the live session and its private writes.
#[derive(Clone, Default)]
pub struct MemoryJournal(Arc<Records>);

impl MemoryJournal {
    pub fn visit(
        &self,
        mut visitor: impl FnMut(&str, &str) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        for (gid, image) in self.0.iter() {
            visitor(gid, image)?;
        }
        Ok(())
    }
    pub fn insert(&mut self, gid: &str, image: String) -> StorageBackendResult<()> {
        if self.0.get(gid).is_some() {
            return Err(duplicate());
        }
        Arc::make_mut(&mut self.0).insert(gid.to_owned(), image)?;
        Ok(())
    }
    pub fn take<T>(
        &self,
        gid: &str,
        inspect: impl FnOnce(&str) -> StorageBackendResult<T>,
    ) -> StorageBackendResult<(T, Self)> {
        let image = self.0.get(gid).ok_or_else(missing)?;
        let value = inspect(image)?;
        let mut next = (*self.0).clone();
        next.remove(gid)?;
        Ok((value, Self(Arc::new(next))))
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod image;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use image::{CapturedJournal, JournalInput};

fn missing() -> StorageBackendError {
    StorageBackendError::Other("prepared transaction disappeared before completion".into())
}
fn duplicate() -> StorageBackendError {
    StorageBackendError::Other("prepared transaction identifier already registered".into())
}

/// An independent session publishes the prepared record. Its insert
/// participates in the same first-writer validation as other catalog writes.
pub fn publish(catalog: &dyn CatalogFacade, gid: &str, image: &str) -> StorageBackendResult<()> {
    let key = key(gid);
    if catalog.get_metadata(&key)?.is_some() {
        return Err(duplicate());
    }
    catalog.set_metadata(&key, image)
}

pub fn visit(
    catalog: &dyn CatalogFacade,
    mut visitor: impl FnMut(&str, &str) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    catalog.visit_metadata_with_prefix(PREFIX, &mut |name, image| {
        let gid = name.strip_prefix(PREFIX).ok_or_else(missing)?;
        visitor(gid, image)
    })
}

pub fn consume<T>(
    catalog: &dyn CatalogFacade,
    gid: &str,
    inspect: impl FnOnce(&str) -> StorageBackendResult<T>,
) -> StorageBackendResult<T> {
    let key = key(gid);
    let image = catalog.get_metadata(&key)?.ok_or_else(missing)?;
    let value = inspect(&image)?;
    catalog.delete_metadata(&key)?;
    Ok(value)
}
