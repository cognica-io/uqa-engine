//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Equality postings and coverage for a transaction's private native records. When the committed field covers the documents, private support is complete precisely when the document identities that changed presence equal the posting identities that changed presence. The signed field adjustment plus the number of document flips is the cardinality of that symmetric difference, including for sparse or temporarily dangling writes.

use super::{
    decode_record, invalid, NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordOwner,
};
use crate::btree_index::{decode_value, equality};
use rusqlite::types::ValueRef;
use uqa_core::{memory::BudgetedVec, DocId};
use uqa_storage::{
    mvcc::{
        PreparedRecordWrite, PrivatePostingLists, PrivateRecordChanges, PrivateRecordIndexLayout,
        PrivateRecordIndexSnapshot, RecordWrite, VersionError, VersionResult,
    },
    read_control::StorageReadControl,
};

mod postings;
pub(crate) use postings::Postings;

// Canonical native document and posting identities start with zero. The nonzero tags address derived records in the same root.
const DOCUMENT_FLIPS: u8 = 1;
const FLIPPED_FIELDS: u8 = 2;
const SUPPORT_ADJUSTMENT: u8 = 3;
const UNSUPPORTED: u8 = 4;
const BUCKET: u8 = 5;

pub(crate) struct Layout;

impl PrivateRecordIndexLayout for Layout {
    fn selects(&self, key: &[u8]) -> bool {
        NativeRecordIdentity::decode(key)
            .is_ok_and(|id| matches!(id.family(), Family::Documents | Family::BtreeIndexEntries))
    }

    fn update(
        &self,
        records: &PrivateRecordChanges,
        lists: &mut PrivatePostingLists,
        write: &PreparedRecordWrite,
        previously_live: bool,
        control: &StorageReadControl,
    ) -> VersionResult<bool> {
        let identity = NativeRecordIdentity::decode(write.key())?;
        let live = write.value().is_some();
        let changed_presence = live != previously_live;
        if identity.family() == Family::Documents && !changed_presence {
            return Ok(true);
        }
        // A malformed raw record is still diagnosed by the native read or publication that interprets it. It cannot supply an index certificate.
        let (scope, signed_id) =
            match NativeRecordIdentity::split_document_key(write.key(), control) {
                Ok(parts) => parts,
                Err(VersionError::InvalidEncoding(_)) => return Ok(false),
                Err(error) => return Err(error),
            };
        let Ok(id) = DocId::try_from(signed_id) else {
            return Ok(false);
        };
        let mut store = Writer {
            records,
            lists,
            control,
        };
        match identity.family() {
            Family::Documents => store.document_flip(scope, write.key())?,
            Family::BtreeIndexEntries => {
                let doc = NativeRecordIdentity::new(Family::Documents, identity.owner())?
                    .encode_key(&[ValueRef::Integer(signed_id)], control)?;
                if changed_presence {
                    store.posting_flip(scope, &doc)?;
                }
                let key = if let Some(bytes) = write.value() {
                    let row = match decode_record(write.key(), bytes, control) {
                        Ok((_, row)) => row,
                        Err(VersionError::InvalidEncoding(_)) => return Ok(false),
                        Err(error) => return Err(error),
                    };
                    let Some(value) = row[3]
                        .as_str()
                        .ok()
                        .and_then(|text| decode_value(text).ok())
                    else {
                        return Ok(false);
                    };
                    equality::key(&value, control)
                        .map_err(|error| crate::mvcc::Error::from(error).into_version())?
                } else {
                    None
                };
                store.posting(scope, write.key(), id, live, key.as_deref())?;
            }
            _ => unreachable!("selected native index family"),
        }
        Ok(true)
    }
}

/// The length separates arbitrary scopes, including text, blob and composite comparison keys, from their ordered suffix.
fn address(
    tag: u8,
    scope: &[u8],
    suffix: &[u8],
    control: &StorageReadControl,
) -> VersionResult<BudgetedVec<u8>> {
    let mut key = BudgetedVec::new(control.memory());
    key.push(tag)?;
    key.extend_from_slice(
        &u64::try_from(scope.len())
            .map_err(|_| invalid("private B-tree scope exceeds address space"))?
            .to_be_bytes(),
    )?;
    key.extend_from_slice(scope)?;
    key.extend_from_slice(suffix)?;
    Ok(key)
}

fn counter(record: Option<&PreparedRecordWrite>) -> VersionResult<i64> {
    record
        .and_then(PreparedRecordWrite::value)
        .map_or(Ok(0), |bytes| {
            Ok(i64::from_be_bytes(
                bytes
                    .try_into()
                    .map_err(|_| invalid("invalid private B-tree counter"))?,
            ))
        })
}

struct Writer<'a> {
    records: &'a PrivateRecordChanges,
    lists: &'a mut PrivatePostingLists,
    control: &'a StorageReadControl,
}

impl Writer<'_> {
    fn get(&self, key: &[u8]) -> VersionResult<Option<PreparedRecordWrite>> {
        self.records.get(key, self.control)
    }

    fn put(&self, key: &[u8], value: Option<&[u8]>) -> VersionResult<()> {
        self.records.apply(
            &[RecordWrite {
                key,
                expected: None,
                value,
            }],
            self.control,
        )
    }

    fn marked(&self, key: &[u8]) -> VersionResult<bool> {
        Ok(self
            .get(key)?
            .as_ref()
            .and_then(PreparedRecordWrite::value)
            .is_some())
    }

    fn increment(&self, tag: u8, scope: &[u8], delta: i64) -> VersionResult<()> {
        let key = address(tag, scope, &[], self.control)?;
        let count = counter(self.get(&key)?.as_ref())?
            .checked_add(delta)
            .ok_or_else(|| invalid("private B-tree population overflow"))?;
        self.put(&key, Some(&count.to_be_bytes()))
    }

    fn document_flip(&self, owner: &[u8], doc: &[u8]) -> VersionResult<()> {
        let adding = !self.marked(doc)?;
        let delta = if adding { 1 } else { -1 };
        self.increment(DOCUMENT_FLIPS, owner, delta)?;
        self.put(doc, adding.then_some(&[]))?;
        // Only fields with a flipped posting for this one document can change its intersection with the document flips.
        let prefix = address(FLIPPED_FIELDS, doc, &[], self.control)?;
        self.records
            .snapshot()?
            .visit(&prefix, None, self.control, &mut |record| {
                if record.value().is_some() {
                    self.increment(
                        SUPPORT_ADJUSTMENT,
                        &record.key()[prefix.len()..],
                        -2 * delta,
                    )?;
                }
                Ok(true)
            })
    }

    fn posting_flip(&self, field: &[u8], doc: &[u8]) -> VersionResult<()> {
        let key = address(FLIPPED_FIELDS, doc, field, self.control)?;
        let adding = !self.marked(&key)?;
        let direction = if self.marked(doc)? { -1 } else { 1 };
        self.increment(
            SUPPORT_ADJUSTMENT,
            field,
            if adding { direction } else { -direction },
        )?;
        self.put(&key, adding.then_some(&[]))
    }

    fn posting(
        &mut self,
        field: &[u8],
        entry: &[u8],
        id: DocId,
        live: bool,
        key: Option<&[u8]>,
    ) -> VersionResult<()> {
        let old = self.get(entry)?;
        let previous = old.as_ref().and_then(PreparedRecordWrite::value);
        // An empty stored value denotes a live unsupported domain. Every supported encoded key has a type tag.
        let current = live.then(|| key.unwrap_or_default());
        if previous == current && old.is_some() {
            return Ok(());
        }
        for (encoded, adding) in [(previous, false), (current, true)] {
            if let Some(encoded) = encoded {
                if encoded.is_empty() {
                    self.increment(UNSUPPORTED, field, if adding { 1 } else { -1 })?;
                } else {
                    self.change_bucket(field, encoded, id, adding)?;
                }
            }
        }
        // Keep a tombstone even for a deletion of a previously committed entry. It masks any physical hit for that document.
        self.put(entry, current)
    }
}

pub(crate) struct Selection<'a> {
    index: &'a PrivateRecordIndexSnapshot,
    field: BudgetedVec<u8>,
    control: &'a StorageReadControl,
}

impl<'a> Selection<'a> {
    pub(crate) fn new(
        index: &'a PrivateRecordIndexSnapshot,
        owner: NativeRecordOwner,
        field: ValueRef<'_>,
        control: &'a StorageReadControl,
    ) -> VersionResult<Self> {
        let field = NativeRecordIdentity::new(Family::BtreeIndexEntries, owner)?
            .encode_prefix(&[field], control)?;
        Ok(Self {
            index,
            field,
            control,
        })
    }

    pub(crate) fn complete(&self, owner: NativeRecordOwner) -> VersionResult<bool> {
        let documents = NativeRecordIdentity::new(Family::Documents, owner)?
            .encode_prefix(&[], self.control)?;
        let read = |tag, scope: &[u8]| {
            let key = address(tag, scope, &[], self.control)?;
            #[cfg(test)]
            crate::btree_index::probe::private_work::SEEKS.with(|count| count.set(count.get() + 1));
            counter(self.index.records().get(&key, self.control)?.as_ref())
        };
        Ok(
            read(DOCUMENT_FLIPS, &documents)?.checked_add(read(SUPPORT_ADJUSTMENT, &self.field)?)
                == Some(0)
                && read(UNSUPPORTED, &self.field)? == 0,
        )
    }

    pub(crate) fn masks(&self, id: DocId) -> VersionResult<bool> {
        let mut key = BudgetedVec::new(self.control.memory());
        key.extend_from_slice(&self.field)?;
        let id = i64::try_from(id).map_err(|_| invalid("document ID exceeds SQLite INTEGER"))?;
        key.extend_from_slice(&NativeRecordIdentity::integer_component(id))?;
        #[cfg(test)]
        crate::btree_index::probe::private_work::COUNTERPARTS
            .with(|count| count.set(count.get() + 1));
        Ok(self.index.records().metadata(&key, self.control)?.is_some())
    }
}
