//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction identities owned by active frames and their savepoints.

use super::cross_process::{row_claim, ClaimIdentity, RowByte};
use super::{Arc, RowLockManager, SQLError, Weak};
use std::collections::{BTreeSet, HashMap};

pub(super) use uqa_sql::catalog::type_metadata::FIRST_TRANSACTION_XID;

pub(super) const fn following_xid(xid: u32) -> u32 {
    match xid.checked_add(1) {
        Some(next) => next,
        None => FIRST_TRANSACTION_XID,
    }
}

/// `PostgreSQL` orders live normal transaction IDs by signed distance across wraparound.
pub(super) const fn xid_distance(first: u32, second: u32) -> i32 {
    first.wrapping_sub(second).cast_signed()
}

pub(super) const fn older_xid(first: u32, second: u32) -> u32 {
    if xid_distance(first, second) < 0 {
        first
    } else {
        second
    }
}

/// A backend slot and its nonzero local transaction number identify one live transaction.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct VirtualTransactionId {
    pub backend: u32,
    pub local: u32,
}

impl std::fmt::Display for VirtualTransactionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.backend, self.local)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TransactionLockId {
    Virtual(VirtualTransactionId),
    Assigned(u32),
}

pub(super) struct BackendLocks {
    pub(super) origin: Option<super::origins::Attachment>,
    pub(super) slots: Vec<uqa_storage::replication_log::slots::Slot>,
    pub(super) pid: i32,
    pub(super) activity: Option<Weak<dyn crate::catalog::activity::BackendActivitySource>>,
    pub(super) number: u32,
    local: u32,
    pub(super) active: Weak<VirtualTransaction>,
    pub(super) snapshots: super::snapshots::BackendSnapshots,
    assigned: BTreeSet<u32>,
    /// A released savepoint can still be named in a row until the outer transaction ends.
    subtransactions: HashMap<u32, Subtransaction>,
    pub(super) wait: Option<(TransactionLockId, i64)>,
}

#[derive(Clone, Copy)]
struct Subtransaction {
    parent: u32,
    root: u32,
}

impl BackendLocks {
    pub(super) fn top_level_xid(&self) -> Option<u32> {
        self.assigned
            .iter()
            .copied()
            .find(|xid| !self.subtransactions.contains_key(xid))
    }

    pub(super) fn active_ancestor(&self, mut xid: u32) -> Option<u32> {
        while !self.assigned.contains(&xid) {
            xid = self.subtransactions.get(&xid)?.parent;
        }
        Some(xid)
    }

    /// Includes released savepoints whose outer transaction still controls their outcome.
    pub(super) fn running_xids(&self) -> impl Iterator<Item = u32> + '_ {
        self.assigned.iter().copied().chain(
            self.subtransactions
                .keys()
                .copied()
                .filter(|xid| !self.assigned.contains(xid) && self.active_ancestor(*xid).is_some()),
        )
    }

    pub(super) fn wait_for_transaction(&mut self, target: Option<TransactionLockId>) {
        if self.wait.map(|(current, _)| current) != target {
            self.wait = target.map(|id| (id, uqa_core::clock_timestamp_micros()));
        }
    }

    pub(super) fn transaction_ids(&self) -> impl Iterator<Item = TransactionLockId> + '_ {
        let active = (self.active.strong_count() != 0).then_some(TransactionLockId::Virtual(
            VirtualTransactionId {
                backend: self.number,
                local: self.local,
            },
        ));
        active.into_iter().chain(
            self.assigned
                .iter()
                .copied()
                .map(TransactionLockId::Assigned),
        )
    }

    pub(super) fn new(pid: i32, number: u32) -> Self {
        Self {
            pid,
            activity: None,
            origin: None,
            slots: Vec::new(),
            number,
            local: 0,
            active: Weak::new(),
            snapshots: super::snapshots::BackendSnapshots::default(),
            assigned: BTreeSet::new(),
            subtransactions: HashMap::new(),
            wait: None,
        }
    }
}

/// A transaction or savepoint owns its ID lock until its execution boundary releases it.
pub struct TransactionLock {
    manager: Arc<RowLockManager>,
    session: u64,
    id: TransactionLockId,
    subcommitted: bool,
}

/// A backend's outer transaction owns both its virtual XID lock and the activity rows read in that transaction.
pub struct VirtualTransaction {
    _lock: TransactionLock,
    stable_latest_xid: parking_lot::Mutex<Option<u32>>,
    pub(super) fixed_snapshot: std::sync::OnceLock<Arc<super::RegisteredTransactionSnapshot>>,
    pub(super) activity_snapshot:
        parking_lot::Mutex<Option<super::observation::BackendActivityRows>>,
}

impl TransactionLock {
    fn new(manager: &Arc<RowLockManager>, session: u64, id: TransactionLockId) -> Self {
        Self {
            manager: Arc::clone(manager),
            session,
            id,
            subcommitted: false,
        }
    }

    /// A released subtransaction stops holding its own XID lock. Its tuple versions and locks remain members of the parent transaction.
    pub fn subcommit(mut self) {
        self.subcommitted = true;
    }

    pub const fn assigned_xid(&self) -> Option<u32> {
        match self.id {
            TransactionLockId::Assigned(xid) => Some(xid),
            TransactionLockId::Virtual(_) => None,
        }
    }
}

pub(super) fn native_claim(id: TransactionLockId) -> super::ByteClaim {
    row_claim(ClaimIdentity::Transaction(id), RowByte::Row, true)
}

pub(super) fn wait_claim(transaction: TransactionLockId) -> super::ByteClaim {
    row_claim(ClaimIdentity::Transaction(transaction), RowByte::Row, false)
}

impl RowLockManager {
    /// Whether this tuple member has a live transaction, including a released savepoint whose ancestor still owns an XID lock.
    pub fn transaction_in_progress(&self, xid: std::num::NonZeroU32) -> Result<bool, SQLError> {
        let _snapshot = self.prepared_admission()?;
        if self.prepared_holds_xid(xid.get())
            || self
                .state
                .lock()
                .backends
                .values()
                .any(|backend| backend.active_ancestor(xid.get()).is_some())
        {
            return Ok(true);
        }
        self.coordinator()?.map_or(Ok(false), |coordinator| {
            coordinator
                .transaction_in_progress(xid.get())
                .map_err(SQLError::Internal)
        })
    }

    /// Whether the creator of a visible tuple belongs to this session's running transaction, including a released savepoint.
    pub fn owns_visible_tuple_xmin(&self, session: u64, xmin: u32) -> bool {
        self.state
            .lock()
            .backends
            .get(&session)
            .and_then(|backend| backend.active_ancestor(xmin))
            .is_some()
    }

    /// Observe the outermost XID, or the next allocatable ID if this transaction
    /// has not yet written. A later write or a savepoint cannot change the answer.
    pub fn stable_latest_xid(&self, session: u64) -> Result<u32, SQLError> {
        let (transaction, assigned) = {
            let state = self.state.lock();
            let backend = state.backends.get(&session).ok_or_else(|| {
                SQLError::Internal("transaction backend is not registered".into())
            })?;
            (backend.active.upgrade(), backend.top_level_xid())
        };
        let observe = || assigned.map_or_else(|| self.read_next_xid(), Ok);
        let Some(transaction) = transaction else {
            return observe();
        };
        let mut stable = transaction.stable_latest_xid.lock();
        if let Some(xid) = *stable {
            return Ok(xid);
        }
        let xid = observe()?;
        *stable = Some(xid);
        Ok(xid)
    }

    /// A nested statement joins its backend's current virtual transaction. The last owner ends it.
    pub fn begin_virtual_transaction(
        self: &Arc<Self>,
        session: u64,
    ) -> Result<Arc<VirtualTransaction>, SQLError> {
        let mut state = self.state.lock();
        let backend = state
            .backends
            .get_mut(&session)
            .ok_or_else(|| SQLError::Internal("transaction backend is not registered".into()))?;
        if let Some(active) = backend.active.upgrade() {
            return Ok(active);
        }
        let local = backend.local.wrapping_add(1).max(1);
        let id = VirtualTransactionId {
            backend: backend.number,
            local,
        };
        let id = TransactionLockId::Virtual(id);
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .claim_transaction(session, id)
                .map_err(SQLError::Internal)?;
        }
        let active = Arc::new(VirtualTransaction {
            _lock: TransactionLock::new(self, session, id),
            stable_latest_xid: parking_lot::Mutex::new(None),
            fixed_snapshot: std::sync::OnceLock::new(),
            activity_snapshot: parking_lot::Mutex::new(None),
        });
        backend.local = local;
        backend.active = Arc::downgrade(&active);
        Ok(active)
    }

    /// Claim the XID allocated for a tuple version or row mark at this transaction level.
    pub fn assign_transaction_id(
        self: &Arc<Self>,
        session: u64,
    ) -> Result<TransactionLock, SQLError> {
        self.assign_transaction_id_with_parent(session, None)
    }

    /// Retain the parent of a savepoint XID for waiters following a committed subtransaction.
    pub fn assign_transaction_id_with_parent(
        self: &Arc<Self>,
        session: u64,
        parent: Option<u32>,
    ) -> Result<TransactionLock, SQLError> {
        let mut state = self.state.lock();
        let backend = state
            .backends
            .get_mut(&session)
            .ok_or_else(|| SQLError::Internal("transaction backend is not registered".into()))?;
        let ancestry = parent
            .map(|parent| {
                if !backend.assigned.contains(&parent) {
                    return Err(SQLError::Internal(
                        "subtransaction parent is not active in this backend".into(),
                    ));
                }
                let root = backend
                    .subtransactions
                    .get(&parent)
                    .map_or(parent, |ancestor| ancestor.root);
                Ok(Subtransaction { parent, root })
            })
            .transpose()?;
        let xid = match self.coordinator()? {
            Some(coordinator) => coordinator
                .assign_transaction_xid(session, ancestry.map(|sub| (sub.parent, sub.root)))
                .map_err(SQLError::Internal)?,
            None => self.local_transaction_ids.allocate(),
        };
        if let Some(ancestry) = ancestry {
            backend.subtransactions.insert(xid, ancestry);
        }
        backend.assigned.insert(xid);
        Ok(TransactionLock::new(
            self,
            session,
            TransactionLockId::Assigned(xid),
        ))
    }

    /// Wait for exactly the captured virtual transaction. A new transaction in the same backend cannot extend the wait.
    pub(crate) fn wait_for_virtual_transaction(
        &self,
        session_id: u64,
        transaction: VirtualTransactionId,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<(), SQLError> {
        let id = TransactionLockId::Virtual(transaction);
        let started = std::time::Instant::now();
        let wait = super::CrossWaitGuard::new(self.coordinator()?, session_id);
        let result = (|| loop {
            cancel.check_lock_wait(started)?;
            if !self
                .transaction_locks()?
                .iter()
                .any(|(_, held)| *held == id)
            {
                return Ok(());
            }
            let mut state = self.state.lock();
            if let Some(backend) = state.backends.get_mut(&session_id) {
                backend.wait_for_transaction(Some(id));
            }
            if wait.register(&mut state, Some(wait_claim(id)))? {
                self.wake.notify_all();
            } else {
                self.wake.wait_for(
                    &mut state,
                    cancel.lock_wait_slice(started, super::WAIT_SLICE),
                );
            }
        })();
        if let Some(backend) = self.state.lock().backends.get_mut(&session_id) {
            backend.wait_for_transaction(None);
        }
        result
    }

    /// Take the transaction part of the heavyweight lock snapshot across all live SQL backends.
    pub fn transaction_locks(&self) -> Result<Vec<(i32, TransactionLockId)>, SQLError> {
        Ok(self
            .observed_locks()?
            .into_iter()
            .filter(|lock| lock.wait_started.is_none())
            .filter_map(|lock| match lock.target {
                super::LockTarget::Transaction(id) => Some((lock.pid, id)),
                _ => None,
            })
            .collect())
    }
}

impl Drop for TransactionLock {
    fn drop(&mut self) {
        let mut state = self.manager.state.lock();
        let coordinator = self.manager.coordinator().ok().flatten();
        if let Some(backend) = state.backends.get_mut(&self.session) {
            match self.id {
                TransactionLockId::Assigned(xid) => {
                    backend.assigned.remove(&xid);
                    if !self.subcommitted && !backend.subtransactions.is_empty() {
                        if backend.subtransactions.remove(&xid).is_none() {
                            backend.subtransactions.retain(|_, sub| sub.root != xid);
                        }
                        if let Some(coordinator) = coordinator {
                            coordinator.retire_subtransactions(xid);
                        }
                    }
                }
                TransactionLockId::Virtual(id) if backend.local == id.local => {
                    backend.active = Weak::new();
                }
                TransactionLockId::Virtual(_) => {}
            }
        }
        if let Some(coordinator) = coordinator {
            coordinator.release(self.session, &[native_claim(self.id)]);
        }
        drop(state);
        self.manager.wake.notify_all();
    }
}
