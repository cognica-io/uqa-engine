//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Process-wide logical row locks for `FOR UPDATE` / `FOR SHARE`.
//!
//! Locks follow `PostgreSQL` 18 tuple-lock conflict rules and are held until the owning session's transaction ends or a savepoint rolls back the acquisition. Sessions inside one process arbitrate through the in-memory lock table; engines in separate OS processes over the same durable database additionally coordinate through native byte-range locks on a sidecar file next to the database.

// The child selector follows the test's module and function on every platform.
#[cfg(all(test, any(windows, all(unix, not(target_os = "emscripten")))))]
macro_rules! lock_peer_command {
    ($test:ident) => {{
        let _: fn() = $test;
        let (_, case) = concat!(module_path!(), "::", stringify!($test))
            .split_once("::")
            .unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--ignored",
            "--exact",
            case,
            "--nocapture",
            "--test-threads=1",
        ]);
        command
    }};
}

mod batch;
pub mod binding;
mod change_gate;
mod change_resolution;
mod changes;
mod cleanup;
mod comparison;
mod cross_process;
mod deadlock;
mod fastpath;
mod prepared;
pub(crate) use fastpath::relation_database;
pub use prepared::{Participant as PreparedParticipant, Reader as PreparedReader};
mod activity_publication;
mod grants;
mod identity;
mod identity_registry;
mod observation;
pub mod origins;
pub(crate) mod slot_activity;
mod temporary_slots;
pub use activity_publication::BackendActivityPublisher;
mod physical_changes;
mod registry;
mod relation;
mod relation_queue;
mod row_transactions;
mod sequence_positions;
mod snapshots;
pub use snapshots::{
    ActiveTransactionSnapshot, HeapRemovalHorizon, RegisteredTransactionSnapshot,
    TransactionSnapshot, TransactionSnapshotBaseline,
};
mod recovery;
pub(crate) mod shared_memory;
pub mod shared_objects;
mod status;
pub mod temporary_roles;
mod transaction_locks;
pub use recovery::RecoveredTransactionIDs;
pub use status::{LockTarget, ObservedLock};
mod waits;
pub use transaction_locks::{
    TransactionLock, TransactionLockId, VirtualTransaction, VirtualTransactionId,
};

pub use change_gate::{RowChangePreparation, RowChangePublication};
use change_resolution::{
    epoch_is_after, mutation_strength, normalize_pending_row_changes, remove_inactive_versions,
    resolve_local_change_target, row_has_waiter,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use uqa_core::DocId;
use uqa_sql::ast::LockStrength;
use uqa_sql::SQLError;

use cross_process::{
    change_gate_claim, row_byte_claims, table_hash, ByteClaim, FileLockCoordinator,
};
pub use physical_changes::PhysicalRowChangeTarget;
use physical_changes::{resolve_local_physical_change_target, LocalPhysicalRowChangeTarget};

const WAIT_SLICE: Duration = Duration::from_millis(50);
const CHANGE_GATE_WAIT_LIMIT: Duration = Duration::from_secs(30);
const CHANGE_GATE_SESSION: u64 = u64::MAX;

#[cfg(test)]
use change_gate::change_gate_timeout;
use changes::{CommittedRowChange, CommittedRowChangeKind};
pub use changes::{
    PendingRowChange, PendingRowChangeKind, RowChangeBaseline, RowChangeObservation,
    RowChangeTarget,
};
use deadlock::WaitResolution;
#[cfg(test)]
use grants::MarkedStrength;
pub use grants::{lock_strengths_conflict, LockAcquire, LockRequest, RowLockAcquisition};
use grants::{rollback_grant, try_grant, GrantAttempt, LockGrant, LockTable};
use identity::{LockRelationIdentity, ManagerIdentity};
pub use identity::{RowLockKey, TupleLockTag, TupleWaitTarget};
pub use identity_registry::KeyReservationIdentity;
pub use registry::{shared_backend_manager, shared_provider_manager};
use relation::RelationLockGrant;
pub use relation::{RelationLockMode, ScopedRelationLock};
use relation_queue::RelationWaitQueues;
pub use sequence_positions::{
    RecordedSequencePosition, SequencePosition, SequencePositionGuard, SequencePositionKey,
};
pub use waits::lock_unavailable;
use waits::CrossWaitGuard;

/// Cross-process coordination attachment for durable file databases. A sidecar that cannot be opened surfaces its reason on the first lock attempt instead of silently degrading to process-local locking.
enum CrossAttachment {
    Active(Arc<FileLockCoordinator>),
    Unavailable(String),
}

pub struct RowLockManager {
    /// A retained baseline keeps the registered manager, and therefore its single native lock descriptor, alive until the reader finishes.
    baseline_owner: Weak<Self>,
    heap_snapshots: Arc<snapshots::HeapSnapshots>,
    next_session: AtomicU64,
    local_transaction_ids: recovery::LocalTransactionIDs,
    /// The OID counter of a database whose storage does not reserve identifiers durably.
    catalog_oids: crate::catalog::identity::CatalogOidCounter,
    namespace_heap: crate::catalog::identity::tuple_heap::CatalogTupleHeap,
    relation_heaps: crate::catalog::identity::tuple_heap::RelationCatalogHeaps,
    identities: identity_registry::IdentityRegistry,
    comparison_keys: std::sync::OnceLock<Arc<comparison::Directory>>,
    next_acquisition: AtomicU64,
    change_gate: RwLock<()>,
    change_preparation: RwLock<()>,
    prepared: prepared::Directory,
    state: Mutex<LockTable>,
    active_io: Arc<uqa_core::io_usage::active::ActiveIORegistry>,
    slot_activity: Mutex<slot_activity::SlotActivity>,
    temporary_roles: Mutex<HashMap<u64, std::collections::BTreeSet<u32>>>,
    /// Held while one sequence's position is read and advanced; it also holds the positions of a database without a lock sidecar.
    sequence_positions: Mutex<sequence_positions::LocalSequencePositions>,
    wake: Condvar,
    cross: Option<CrossAttachment>,
}

#[cfg(test)]
mod tests;

pub mod recheck;
pub mod retry_cache;

pub mod session;
pub mod tuple_headers;

pub mod publication;
