//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cross-process row and relation lock coordination.
//!
//! Independent OS processes opening the same durable database coordinate logical locks through sidecar files next to the database. Relation identities are compared in full and assigned leased native lock slots. Holders and waiters pin their selected slot against reuse. Record locks die with the owning process, so a crashed process can never leave a stale logical lock behind.
//!
//! Row claims are entries of a shared claim table instead of record locks, because a statement may claim any number of rows and each record lock call walks every record lock of its file. An entry names its owning process and session, and the owning process holds one record lock, its liveness byte, for as long as it is attached, so an entry whose owner died is recognized and discarded.
//!
//! Each row has a key byte carrying key-related claims and a row byte carrying row-update claims. Mapping the four `PostgreSQL` tuple-lock strengths onto shared and exclusive claims of those two bytes reproduces the exact `PostgreSQL` 18 tuple-lock conflict matrix across processes:
//!
//! - `FOR KEY SHARE`: shared claim of the key byte.
//! - `FOR SHARE`: shared claim of the row byte.
//! - `FOR NO KEY UPDATE`: exclusive claim of the row byte.
//! - `FOR UPDATE`: exclusive claims of both bytes.
//!
//! The shared claim table identifies each session holding a row byte or a granted relation mode. Wait records name the requested claim, so a waiter can follow conflicting sessions across processes and detect a cycle back to itself.

use uqa_sql::ast::LockStrength;

#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
mod claim_identity;
pub(super) use claim_identity::ClaimIdentity;

use super::{PhysicalRowChangeTarget, RelationLockMode, RowChangeTarget};

impl FileLockCoordinator {
    pub(super) fn claim_transaction(
        &self,
        session: u64,
        id: super::TransactionLockId,
    ) -> Result<(), String> {
        self.try_claim(session, &[super::transaction_locks::native_claim(id)])?
            .map_err(|_| format!("transaction identity {id:?} is already active"))
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) struct PublishedRowChange {
    pub table_hash: u64,
    pub doc_id: u64,
    pub kind: PublishedRowChangeKind,
    pub strength: LockStrength,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) struct PublishedRowIdentity {
    pub table_hash: u64,
    pub doc_id: u64,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) enum PublishedRowChangeKind {
    Update,
    Delete,
    Rewrite(PublishedRowIdentity),
}

/// The sidecar reserves its low addresses for coordination and holder records. Relation locks, process liveness and active wait leases have separate address ranges above them.
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
const RELATION_BASE: u64 = 1 << 20;
const RELATION_SPAN: u64 = 1 << 20;
const ROW_BASE: u64 = 1 << 21;
const CHANGE_GATE_BYTE: u64 = 9;
// Bytes 16..56 hold transaction counters; 56 is the next unallocated coordination byte.
const CHANGE_PREPARATION_BYTE: u64 = 56;
/// `[ROW_BASE, ROW_BASE + 2 * ROW_SPAN)` carried one record lock per row byte before row claims moved to the shared claim table. The range stays reserved so the relation mode bytes above it keep their offsets. Record-lock offsets travel through `off_t`, so the span is sized to the platform's `off_t` width: 2^40 rows on 64-bit `off_t`, and the largest power of two that keeps every offset below `i32::MAX` where `off_t` is 32 bits.
const ROW_SPAN: u64 = row_span_for_offset_width(std::mem::size_of::<OffsetWidth>());
const RELATION_MODE_BASE: u64 = ROW_BASE + 2 * ROW_SPAN;
const RELATION_WAIT_BASE: u64 = RELATION_MODE_BASE + 8 * RELATION_SPAN;
/// One liveness byte for each process attached to the row claim table, which only the file coordinator keeps.
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
const PROCESS_LIVENESS_BASE: u64 = RELATION_WAIT_BASE + 8 * RELATION_SPAN;
/// Row descriptors set the top bit, which no record-lock offset uses. The low bit selects the key/row mode; complete identity travels separately and never depends on this descriptor.
const ROW_CLAIM: u64 = 1 << 63;

#[cfg(all(unix, not(target_os = "emscripten")))]
type OffsetWidth = libc::off_t;
#[cfg(not(all(unix, not(target_os = "emscripten"))))]
type OffsetWidth = i64;

const fn row_span_for_offset_width(bytes: usize) -> u64 {
    if bytes >= 8 {
        1 << 40
    } else {
        // (i32::MAX - ROW_BASE) / 2 rounded down to a power of two.
        1 << 29
    }
}

/// One advisory byte claim: `write` claims the byte exclusively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ByteClaim {
    pub offset: u64,
    pub write: bool,
    pub row: Option<ClaimIdentity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) enum RelationClaimWait {
    AdmissionBusy,
    Conflict(ByteClaim),
}

pub(super) const fn change_gate_claim(write: bool) -> ByteClaim {
    ByteClaim {
        offset: CHANGE_GATE_BYTE,
        write,
        row: None,
    }
}

pub(super) const fn change_preparation_claim() -> ByteClaim {
    ByteClaim {
        offset: CHANGE_PREPARATION_BYTE,
        write: true,
        row: None,
    }
}

/// One of the two claimable bytes of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) enum RowByte {
    Key,
    Row,
}

/// The row identity and byte a claim addresses, or `None` for a record-lock claim.
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "emscripten")))),
    allow(dead_code)
)]
pub(super) fn row_claim_address(claim: ByteClaim) -> Option<(ClaimIdentity, RowByte)> {
    claim.row.map(|identity| {
        (
            identity,
            if claim.offset & 1 == 0 {
                RowByte::Key
            } else {
                RowByte::Row
            },
        )
    })
}

pub(super) fn row_claim(identity: ClaimIdentity, byte: RowByte, write: bool) -> ByteClaim {
    ByteClaim {
        offset: ROW_CLAIM | u64::from(byte == RowByte::Row),
        write,
        row: Some(identity),
    }
}

pub(super) fn row_byte_claims(
    identity: ClaimIdentity,
    strength: LockStrength,
) -> smallvec::SmallVec<[ByteClaim; 2]> {
    use smallvec::smallvec;
    match strength {
        LockStrength::ForKeyShare => smallvec![row_claim(identity, RowByte::Key, false)],
        LockStrength::ForShare => smallvec![row_claim(identity, RowByte::Row, false)],
        LockStrength::ForNoKeyUpdate => smallvec![row_claim(identity, RowByte::Row, true)],
        LockStrength::ForUpdate => smallvec![
            row_claim(identity, RowByte::Key, true),
            row_claim(identity, RowByte::Row, true),
        ],
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) fn relation_byte_claims(relation: u64, mode: RelationLockMode) -> [ByteClaim; 1] {
    [relation_mode_claim(relation, mode, false)]
}

/// Each held mode occupies its own shared byte. Admission checks incompatible bytes exclusively before publishing a new holder; this also represents mutually conflicting modes that are individually self-compatible.
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) fn relation_mode_claim(relation: u64, mode: RelationLockMode, write: bool) -> ByteClaim {
    ByteClaim {
        offset: RELATION_MODE_BASE + relation * 8 + mode as u64,
        write,
        row: None,
    }
}

/// Identify a granted relation mode by its native record-lock address.
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
fn held_relation_mode(offset: u64) -> Option<RelationLockMode> {
    let index = offset.checked_sub(RELATION_MODE_BASE)?;
    (index < 8 * RELATION_SPAN).then(|| RelationLockMode::ALL[(index % 8) as usize])
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
fn requested_relation(offset: u64) -> Option<(u64, RelationLockMode)> {
    let index = offset.checked_sub(RELATION_WAIT_BASE)?;
    (index < 8 * RELATION_SPAN).then(|| (index / 8, RelationLockMode::ALL[(index % 8) as usize]))
}

/// A wait descriptor names the complete requested mode, including every conflicting holder. This address is metadata only and is never claimed as a native lock byte.
pub(super) fn relation_wait_claim(relation: u64, mode: RelationLockMode) -> ByteClaim {
    ByteClaim {
        offset: RELATION_WAIT_BASE + relation * 8 + mode as u64,
        write: true,
        row: None,
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
fn relation_slot_of_claim(offset: u64) -> Option<u64> {
    [RELATION_MODE_BASE, RELATION_WAIT_BASE]
        .into_iter()
        .find_map(|base| {
            (base..base + 8 * RELATION_SPAN)
                .contains(&offset)
                .then(|| (offset - base) / 8)
        })
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) fn wait_blocking_claims(wanted: ByteClaim) -> impl Iterator<Item = ByteClaim> + Clone {
    let mut claims = [None; 8];
    if let Some((relation, mode)) = requested_relation(wanted.offset) {
        for (index, held) in RelationLockMode::ALL.into_iter().enumerate() {
            if mode.conflicts_with(held) {
                claims[index] = Some(ByteClaim {
                    offset: RELATION_MODE_BASE + relation * 8 + index as u64,
                    write: true,
                    row: None,
                });
            }
        }
    } else {
        claims[0] = Some(wanted);
    }
    claims.into_iter().flatten()
}

/// Stable identity of a structural relation lock target shared by every process.
pub(super) fn table_hash(relation: &[u8]) -> u64 {
    stable_hash(&[relation])
}

/// FNV-1a: the offsets must be identical in every process, so the hash key cannot be process-random.
fn stable_hash(parts: &[&[u8]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in *part {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) use file::{BackendOwner, FileLockCoordinator, RelationIdentityLease};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(super) use file::{journal::JournalReadLease, prepared};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
// Native record locks and process-liveness probes have no stable safe wrapper in std. The unsafe surface is confined to operating-system calls over file handles, process handles, and their plain C data structures.
#[allow(unsafe_code)]
mod file;

#[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
pub(super) use fallback::{FileLockCoordinator, RelationIdentityLease};

#[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
pub(super) use fallback::JournalReadLease;

#[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
mod fallback {
    #[derive(Debug)]
    pub(in crate::row_locks) struct JournalReadLease;

    use super::super::sequence_positions::{
        RecordedSequencePosition, SequencePosition, SequencePositionKey, SequenceSlot,
    };
    use super::{ByteClaim, ClaimIdentity, RelationClaimWait, RelationLockMode};

    /// Targets without native processes use the database's shared process-local lock manager.
    pub(in crate::row_locks) enum FileLockCoordinator {}

    pub(in crate::row_locks) struct RelationIdentityLease<'a>(std::marker::PhantomData<&'a ()>);
    impl RelationIdentityLease<'_> {
        pub(in crate::row_locks) fn slot(&self) -> u64 {
            0
        }
        pub(in crate::row_locks) fn retain(&mut self) {}
    }

    pub(in crate::row_locks) struct RowIdentityLease;
    impl RowIdentityLease {
        pub(in crate::row_locks) fn identity(&self) -> ClaimIdentity {
            ClaimIdentity::Relation {
                generation: 1,
                doc_id: 0,
            }
        }
        pub(in crate::row_locks) fn retain(&mut self) {}
    }

    impl FileLockCoordinator {
        pub(in crate::row_locks) fn set_temporary_slots(
            &self,
            _: u64,
            _: &[uqa_storage::replication_log::slots::Slot],
        ) -> Result<(), String> {
            Err("no shared backend registry".into())
        }
        pub(in crate::row_locks) fn temporary_slots(
            &self,
        ) -> Result<Vec<(i32, uqa_storage::replication_log::slots::Slot)>, String> {
            Err("no shared backend registry".into())
        }
        pub(in crate::row_locks) fn select_origin(
            &self,
            _: u64,
            _: Option<u16>,
        ) -> Result<(), String> {
            Err("no shared backend registry".into())
        }
        pub(in crate::row_locks) fn origin_owner(&self, _: u16) -> Result<Option<i32>, String> {
            Err("no shared backend registry".into())
        }

        pub(in crate::row_locks) fn register_backend(
            &self,
            session: u64,
            _pid: i32,
        ) -> Result<u32, String> {
            u32::try_from(session).map_err(|_| "backend number exhausted".to_owned())
        }

        pub(in crate::row_locks) fn shared_memory_layout(
            &self,
        ) -> Result<crate::row_locks::shared_memory::SharedMemoryLayout, String> {
            Ok(crate::row_locks::shared_memory::SharedMemoryLayout::default())
        }

        pub(in crate::row_locks) fn shared_memory_placement(
            &self,
            _: &uqa_storage::numa::NUMATopology,
            _: &dyn Fn() -> Result<(), uqa_core::QueryCancelled>,
        ) -> Result<Vec<crate::row_locks::shared_memory::RegionPlacement>, uqa_sql::SQLError>
        {
            Ok(Vec::new())
        }

        pub(in crate::row_locks) fn observed_locks(
            &self,
        ) -> Result<Vec<crate::row_locks::ObservedLock>, String> {
            Err("native lock observation is unavailable for this target".into())
        }

        pub(in crate::row_locks) fn store_backend_activity(
            &self,
            _number: u32,
            _session: u64,
            _field: crate::row_locks::activity_publication::StatusField,
            _status: &crate::row_locks::activity_publication::PublishedStatus,
        ) -> Result<(), String> {
            Err("native backend activity is unavailable for this target".into())
        }

        pub(in crate::row_locks) fn remote_backend_activity(
            &self,
        ) -> Result<
            Vec<(
                crate::row_locks::activity_publication::BackendIdentity,
                i32,
                crate::catalog::activity::BackendActivity,
            )>,
            String,
        > {
            Ok(Vec::new())
        }

        pub(in crate::row_locks) fn remote_backend_wait(
            &self,
            _backend: crate::row_locks::activity_publication::BackendIdentity,
            _wait: Option<uqa_sql::catalog::wait_events::BackendWait>,
        ) -> Result<Option<uqa_sql::catalog::wait_events::BackendWait>, String> {
            Ok(None)
        }

        pub(in crate::row_locks) fn slot_releases(
            &self,
        ) -> Result<Vec<crate::row_locks::slot_activity::Release>, String> {
            Err("no shared backend registry".into())
        }
        pub(in crate::row_locks) fn forget_slot_release(
            &self,
            _: crate::row_locks::slot_activity::Release,
        ) -> Result<(), String> {
            Err("no shared backend registry".into())
        }
        pub(in crate::row_locks) fn record_slot_release(
            &self,
            _: crate::row_locks::slot_activity::Release,
        ) -> Result<(), String> {
            Err("no shared backend registry".into())
        }

        pub(in crate::row_locks) fn unregister_backend(&self, _session: u64) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn assign_transaction_xid(
            &self,
            _session: u64,
            _ancestry: Option<(u32, u32)>,
        ) -> Result<u32, String> {
            Err("native transaction XID allocation is unavailable for this target".into())
        }

        pub(in crate::row_locks) fn publish_heap_xmin(&self, _: Option<u32>) -> Result<(), String> {
            Err("native SQL snapshot horizons are unavailable for this target".into())
        }

        pub(in crate::row_locks) fn oldest_heap_xmin(
            &self,
            _: u32,
            _: &uqa_storage::read_control::StorageReadControl,
        ) -> uqa_storage::StorageBackendResult<u32> {
            Err(uqa_storage::StorageBackendError::Other(
                "native SQL snapshot horizons are unavailable for this target".into(),
            ))
        }

        pub(in crate::row_locks) fn collect_running_xids(
            &self,
            _: &uqa_storage::read_control::StorageReadControl,
            _: &mut uqa_core::memory::BudgetedHashSet<u32>,
        ) -> uqa_storage::StorageBackendResult<()> {
            Err(uqa_storage::StorageBackendError::Other(
                "native transaction snapshots are unavailable for this target".into(),
            ))
        }

        pub(in crate::row_locks) fn transaction_snapshot_xmin(&self) -> Result<u32, String> {
            Err("native transaction snapshots are unavailable for this target".into())
        }

        pub(in crate::row_locks) fn retire_subtransactions(&self, _xid: u32) {}

        pub(in crate::row_locks) fn transaction_in_progress(
            &self,
            _xid: u32,
        ) -> Result<bool, String> {
            Ok(false)
        }

        pub(in crate::row_locks) fn bind_row_member(
            &self,
            _session: u64,
            _relation: &[u8],
            _doc_id: u64,
            _strength: super::LockStrength,
            _xid: u32,
        ) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn try_claim_row_member(
            &self,
            session: u64,
            claims: &[ByteClaim],
            _member: (super::LockStrength, u32),
        ) -> Result<Result<(), ByteClaim>, String> {
            self.try_claim(session, claims)
        }

        pub(in crate::row_locks) fn blocking_row_xid(
            &self,
            _session: u64,
            _identity: ClaimIdentity,
            _wanted: super::LockStrength,
        ) -> Result<Option<u32>, String> {
            Ok(None)
        }

        pub(in crate::row_locks) fn blocking_backend_pids(
            &self,
            _pid: i32,
        ) -> Result<Vec<i32>, String> {
            Ok(Vec::new())
        }

        pub(in crate::row_locks) fn pin_row<'a>(
            &'a self,
            _relation: &'a [u8],
            _doc_id: u64,
            cancel: &uqa_core::CancellationToken,
        ) -> Result<RowIdentityLease, uqa_sql::SQLError> {
            cancel.check()?;
            Ok(RowIdentityLease)
        }
        pub(in crate::row_locks) fn release_row_grants(
            &self,
            _session: u64,
            _registry: &crate::row_locks::identity_registry::IdentityRegistry,
            _rows: &[(crate::row_locks::RowLockKey, super::LockStrength)],
        ) {
        }

        pub(in crate::row_locks) fn pin_relation<'a>(
            &'a self,
            _relation: &'a [u8],
            cancel: &uqa_core::CancellationToken,
        ) -> Result<RelationIdentityLease<'a>, uqa_sql::SQLError> {
            cancel.check()?;
            Ok(RelationIdentityLease(std::marker::PhantomData))
        }

        pub(in crate::row_locks) fn release_relation(
            &self,
            _session: u64,
            _relation: &[u8],
            _mode: RelationLockMode,
        ) {
        }

        pub(in crate::row_locks) fn retain_temporary_role(
            &self,
            _session: u64,
            _role: u32,
            cancel: &uqa_core::CancellationToken,
        ) -> Result<(), uqa_sql::SQLError> {
            cancel.check()?;
            Ok(())
        }

        pub(in crate::row_locks) fn release_temporary_role(&self, _session: u64, _role: u32) {}

        /// Without a sidecar the positions stay in the lock manager of this process.
        #[allow(clippy::unused_self)]
        pub(in crate::row_locks) const fn shares_sequence_positions(&self) -> bool {
            false
        }

        pub(in crate::row_locks) fn lock_sequence_positions(&self) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn unlock_sequence_positions(&self) {}

        pub(in crate::row_locks) fn read_sequence_slot(
            &self,
            _key: &SequencePositionKey,
        ) -> Result<SequenceSlot, String> {
            Err("sequence positions are not shared on this target".into())
        }

        pub(in crate::row_locks) fn record_sequence_position(
            &self,
            _key: &SequencePositionKey,
            _position: &SequencePosition,
        ) -> Result<bool, String> {
            Err("sequence positions are not shared on this target".into())
        }

        pub(in crate::row_locks) fn remove_sequence_position(
            &self,
            _key: &SequencePositionKey,
        ) -> Result<(), String> {
            Err("sequence positions are not shared on this target".into())
        }

        pub(in crate::row_locks) fn read_sequence_positions(
            &self,
        ) -> Result<Vec<(SequencePositionKey, RecordedSequencePosition)>, String> {
            Err("sequence positions are not shared on this target".into())
        }

        pub(in crate::row_locks) fn retain_sequence_positions(
            &self,
            _keep: &dyn Fn(&SequencePositionKey) -> bool,
        ) -> Result<(), String> {
            Err("sequence positions are not shared on this target".into())
        }

        pub(in crate::row_locks) fn foreign_temporary_role_reference(
            &self,
            _role: u32,
            cancel: &uqa_core::CancellationToken,
        ) -> Result<bool, uqa_sql::SQLError> {
            cancel.check()?;
            Ok(false)
        }

        pub(in crate::row_locks) fn try_claim(
            &self,
            _session: u64,
            _claims: &[ByteClaim],
        ) -> Result<Result<(), ByteClaim>, String> {
            Ok(Ok(()))
        }

        pub(in crate::row_locks) fn inherit_slot_claim(
            &self,
            _original: u64,
            _successor: u64,
            _relation: u64,
            _mode: RelationLockMode,
        ) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn try_slot_claim(
            &self,
            _session: u64,
            _relation: u64,
            _mode: RelationLockMode,
        ) -> Result<Result<(), RelationClaimWait>, String> {
            Ok(Ok(()))
        }

        pub(in crate::row_locks) fn release(&self, _session: u64, _claims: &[ByteClaim]) {}

        pub(in crate::row_locks) fn register_wait(
            &self,
            _session: u64,
            _claim: ByteClaim,
        ) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn clear_wait(&self, _session: u64) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn resolve_native_wait(
            &self,
            _session: u64,
        ) -> Result<crate::row_locks::WaitResolution, String> {
            Ok(crate::row_locks::WaitResolution::Waiting)
        }
        pub(in crate::row_locks) fn waiting_for_relation(
            &self,
            _session: u64,
            _relation: &[u8],
        ) -> bool {
            false
        }
        #[cfg(test)]
        pub(in crate::row_locks) fn has_local_waits(&self) -> bool {
            false
        }

        pub(in crate::row_locks) fn publish_changes(
            &self,
            _changes: &[super::PublishedRowChange],
        ) -> Result<(), String> {
            Ok(())
        }

        pub(in crate::row_locks) fn pin_change_sequence(
            self: &std::sync::Arc<Self>,
        ) -> Result<(u64, std::sync::Arc<JournalReadLease>), String> {
            Ok((0, std::sync::Arc::new(JournalReadLease)))
        }

        pub(in crate::row_locks) fn allocate_transaction_xid(&self) -> Result<Option<u32>, String> {
            Ok(None)
        }

        pub(in crate::row_locks) fn change_target_after(
            &self,
            _table_hash: u64,
            _doc_id: u64,
            _baseline: u64,
            _wanted: uqa_sql::ast::LockStrength,
        ) -> Result<super::RowChangeTarget, String> {
            Ok(super::RowChangeTarget::Unchanged)
        }

        pub(in crate::row_locks) fn physical_change_target_after(
            &self,
            _table_hash: u64,
            _doc_id: u64,
            _baseline: u64,
            _wanted: uqa_sql::ast::LockStrength,
        ) -> Result<super::PhysicalRowChangeTarget, String> {
            Ok(super::PhysicalRowChangeTarget::Unchanged)
        }
    }
}
