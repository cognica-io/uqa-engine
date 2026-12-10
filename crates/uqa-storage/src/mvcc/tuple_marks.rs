//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical marks belong to the addressed tuple version even when the SQL transaction that touched it aborts.

use std::num::NonZeroU32;
use uqa_core::{memory::BudgetedVec, TupleLocation};

use super::{MultiXactMember, MultiXactStatus, VersionError, VersionResult};
mod memory;
mod publication;
mod record;
use crate::{
    document_store::identifiers::DocumentIdNamespace, read_control::StorageReadControl,
    StorageBackendResult,
};
pub use memory::{CapturedTupleVersions, MemoryTupleVersions};
pub use publication::{
    PreparedTupleRetirement, TupleRetirementCommand, TupleRetirementEntries,
    TupleRetirementPublication,
};
pub use record::{TupleMarkWrite, TupleVersionOrigin, TupleVersionRecord};

/// The raw xmax word names either a single writer/locker or a group of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TupleXmax {
    Transaction(MultiXactMember),
    MultiXact(NonZeroU32),
}

impl TupleXmax {
    pub(crate) const ENCODED_LEN: usize = size_of::<u8>() + size_of::<u32>();
    const MULTI: u8 = 1;

    pub const fn single(xid: NonZeroU32, status: MultiXactStatus) -> Self {
        Self::Transaction(MultiXactMember { xid, status })
    }

    pub const fn raw(self) -> NonZeroU32 {
        match self {
            Self::Transaction(member) => member.xid,
            Self::MultiXact(id) => id,
        }
    }

    pub(crate) fn to_le_bytes(self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[0] = match self {
            Self::MultiXact(_) => Self::MULTI,
            Self::Transaction(member) => (member.status as u8) << 1,
        };
        bytes[1..].copy_from_slice(&self.raw().get().to_le_bytes());
        bytes
    }

    pub(crate) fn split(bytes: &[u8]) -> VersionResult<(Self, &[u8])> {
        let (&tag, words) = bytes
            .split_first()
            .ok_or(VersionError::InvalidEncoding("empty tuple mark"))?;
        let (raw, rest) = words
            .split_first_chunk()
            .ok_or(VersionError::InvalidEncoding("truncated tuple xmax"))?;
        let id = NonZeroU32::new(u32::from_le_bytes(*raw))
            .ok_or(VersionError::InvalidEncoding("zero tuple xmax"))?;
        let xmax = match tag {
            Self::MULTI => Self::MultiXact(id),
            single if single & Self::MULTI == 0 => {
                Self::single(id, MultiXactStatus::decode(single >> 1)?)
            }
            _ => {
                return Err(VersionError::InvalidEncoding(
                    "unknown tuple xmax namespace",
                ))
            }
        };
        Ok((xmax, rest))
    }
}

/// The mutable part of a physical tuple header. A lock leaves the tuple's command word alone. A retirement replaces it even when the outgoing command is zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TupleVersionMark {
    pub xmax: TupleXmax,
    pub retiring_command: Option<u32>,
}

impl TupleVersionMark {
    /// Decode a bounded image unit using the same layout as the versioned record stores.
    pub async fn read_image(
        input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        TupleVersionMark::try_from(TupleVersionRecord::read_image(input).await?)
            .map_err(VersionError::into_storage_error)
    }

    /// The tag identifies the xmax namespace. A trailing command word exists only for a version that was retired.
    pub fn encode(self, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        TupleVersionRecord::from(self).encode(control)
    }

    pub fn decode(bytes: &[u8]) -> VersionResult<Self> {
        TupleVersionRecord::decode(bytes)?.try_into()
    }

    fn decode_payload(bytes: &[u8]) -> VersionResult<Self> {
        let (xmax, command) = TupleXmax::split(bytes)?;
        let retiring_command = if command.is_empty() {
            None
        } else {
            Some(u32::from_le_bytes(command.try_into().map_err(|_| {
                VersionError::InvalidEncoding("invalid tuple command width")
            })?))
        };
        Ok(Self {
            xmax,
            retiring_command,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TupleMarkChange {
    Lock(TupleXmax),
    Retire { xmax: TupleXmax, command: u32 },
}

impl TupleMarkChange {
    pub const fn apply(self, previous: Option<TupleVersionMark>) -> TupleVersionMark {
        match self {
            Self::Lock(xmax) => TupleVersionMark {
                xmax,
                retiring_command: match previous {
                    Some(mark) => mark.retiring_command,
                    None => None,
                },
            },
            Self::Retire { xmax, command } => TupleVersionMark {
                xmax,
                retiring_command: Some(command),
            },
        }
    }
}

/// One installed heap slot from a stable snapshot of a table generation. Returning false stops the scan.
pub type TupleVersionVisitor<'a> =
    dyn FnMut(TupleLocation, TupleVersionRecord) -> StorageBackendResult<bool> + 'a;

/// Address and payload of installed slots in a physical record family.
pub trait TupleDirectoryRecordLayout {
    fn prefix(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>>;

    fn decode_entry(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<(TupleLocation, TupleVersionRecord)>;
}

/// Physical record addressing and encoding. Object, storage generation and tuple address together select a single physical version across relation renames and rewrites.
pub trait TupleMarkRecordLayout: Send + Sync {
    fn directory(&self) -> Option<&dyn TupleDirectoryRecordLayout> {
        None
    }

    fn key(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>>;

    fn encode(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        mark: TupleVersionMark,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>>;

    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionMark>;

    /// Mark-only layouts keep their existing payload. Layouts that persist row origins override this method and `decode_record` together.
    fn encode_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        record: TupleVersionRecord,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        self.encode(table, location, record.try_into()?, control)
    }

    fn decode_record(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionRecord> {
        self.decode(key, value, control).map(Into::into)
    }
}

/// One retained table generation. Each page releases provider borrows before the next call, so its caller can inspect rows or publish progress between pages.
pub trait TupleVersionScan {
    /// Visit at most `limit` physical records. Return true when another page may follow. Encountering a tombstone advances the scan without visiting a tuple. Returning false from the visitor ends the scan.
    fn visit_next(
        &mut self,
        limit: std::num::NonZeroUsize,
        control: &StorageReadControl,
        visit: &mut TupleVersionVisitor<'_>,
    ) -> StorageBackendResult<bool>;
}

/// Heap pruning keeps an index-referenced line pointer until bulk deletion has completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapPrune {
    MarkDead,
    Free,
}

/// Physical installations retain their origins after rollback and remain visible to maintenance and backup.
pub trait TupleVersionDirectory: Send + Sync {
    /// Database history that owns SQL XIDs written through this directory. Memory restores mark imported retirements at decode time.
    fn history(
        &self,
        _control: &StorageReadControl,
    ) -> StorageBackendResult<Option<super::DatabaseId>> {
        Ok(None)
    }

    fn install_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        origin: TupleVersionOrigin,
        inherited: Option<TupleXmax>,
        command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()>;

    /// Prune only the physical record observed by the caller. A concurrent header change requires a fresh eligibility decision.
    fn prune_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: TupleVersionRecord,
        action: HeapPrune,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool>;

    /// Pin the committed headers of one physical table generation.
    fn scan_records(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Box<dyn TupleVersionScan>>;

    /// Visit this generation's installed slots from one snapshot. The visitor must not re-enter the scanned store.
    fn visit_records(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
        visit: &mut TupleVersionVisitor<'_>,
    ) -> StorageBackendResult<()> {
        let mut scan = self.scan_records(table, control)?;
        while scan.visit_next(std::num::NonZeroUsize::MAX, control, visit)? {}
        Ok(())
    }
}

/// Read or publish the physical header independently of the caller's logical data snapshot. Updating a mark never publishes the caller's private rows.
pub trait TupleVersionMarks: Send + Sync {
    /// Open a scope for preparing independent physical retirements. A returned command must publish its prepared prefix before the SQL command reports its outcome.
    fn begin_retirements(&self) -> Option<TupleRetirementCommand> {
        None
    }

    /// Prepare a change against the invoking session's admission and the exact physical header. Ordinary providers publish the change immediately.
    fn prepare_retirement(
        &self,
        _command: &TupleRetirementCommand,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.compare_exchange_mark(table, location, expected, replacement, control)
    }

    /// A consecutive run of committed record revisions containing only physical tuple headers or their `MultiXact` members in this database. Logical row and catalog caches can span these commits. Physical readers and backup snapshots still distinguish every revision.
    fn committed_tuple_metadata(
        &self,
        _database: super::DatabaseId,
    ) -> Option<std::ops::RangeInclusive<super::CommitSequence>> {
        None
    }

    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>>;

    /// Write the slot independently of logical transaction undo when the provider retains installed row versions.
    fn installations(&self) -> Option<&dyn TupleVersionDirectory> {
        None
    }

    /// Read the physical header and its row identity when supplied by this provider.
    fn read_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionRecord>> {
        Ok(self.read_mark(table, location, control)?.map(Into::into))
    }

    /// Publish the transition for the actual selected row. Providers with mark-only storage retain their ordinary lock and retirement behavior.
    fn publish_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        write: TupleMarkWrite,
        command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        if let Some(command) = command {
            self.prepare_retirement(
                command,
                table,
                location,
                write.expected,
                write.replacement,
                control,
            )
        } else {
            self.compare_exchange_mark(table, location, write.expected, write.replacement, control)
        }
    }

    fn change_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        change: TupleMarkChange,
        control: &StorageReadControl,
    ) -> StorageBackendResult<TupleVersionMark> {
        loop {
            control.check()?;
            let previous = self.read_mark(table, location, control)?;
            let next = change.apply(previous);
            if self.compare_exchange_mark(table, location, previous, next, control)? {
                return Ok(next);
            }
        }
    }

    /// Publish a transition computed from this exact physical header. Compatible lockers may hold the logical row concurrently.
    fn compare_exchange_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_encoding_preserves_both_xmax_namespaces_and_optional_commands() {
        let control = StorageReadControl::with_limit(4096);
        for id in [NonZeroU32::MIN, NonZeroU32::MAX] {
            use MultiXactStatus::{
                ForKeyShare, ForNoKeyUpdate, ForShare, ForUpdate, NoKeyUpdate, Update,
            };
            let singles = [
                ForKeyShare,
                ForShare,
                ForNoKeyUpdate,
                ForUpdate,
                NoKeyUpdate,
                Update,
            ]
            .map(|status| TupleXmax::single(id, status));
            for xmax in singles.into_iter().chain([TupleXmax::MultiXact(id)]) {
                for retiring_command in [None, Some(0), Some(u32::MAX)] {
                    let mark = TupleVersionMark {
                        xmax,
                        retiring_command,
                    };
                    let encoded = mark.encode(&control).unwrap();
                    assert_eq!(TupleVersionMark::decode(&encoded).unwrap(), mark);
                }
            }
        }
    }

    #[test]
    fn mark_encoding_rejects_zero_identifiers_unknown_namespaces_and_partial_words() {
        let bytes = [0, 1, 0, 0, 0, 1, 2, 3, 4, 5];
        for width in 0..=bytes.len() {
            assert_eq!(
                TupleVersionMark::decode(&bytes[..width]).is_ok(),
                matches!(width, 5 | 9)
            );
        }
        for invalid in [
            [0, 0, 0, 0, 0],
            [1, 0, 0, 0, 0],
            [3, 1, 0, 0, 0],
            [12, 1, 0, 0, 0],
        ] {
            assert!(TupleVersionMark::decode(&invalid).is_err());
        }
    }
}
