//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction identities owned by active frames and their savepoints.

use super::cross_process::{row_claim, ClaimIdentity, RowByte};
use super::{Arc, RowLockManager, SQLError, Weak};
use std::collections::BTreeSet;

/// A backend slot and its nonzero local transaction number identify one live transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    pub(super) pid: i32,
    number: u32,
    local: u32,
    active: Weak<TransactionLock>,
    assigned: BTreeSet<u32>,
}

impl BackendLocks {
    pub(super) fn new(pid: i32, number: u32) -> Self {
        Self {
            pid,
            number,
            local: 0,
            active: Weak::new(),
            assigned: BTreeSet::new(),
        }
    }
}

/// A transaction or savepoint owns its ID lock until its execution boundary releases it.
pub struct TransactionLock {
    manager: Arc<RowLockManager>,
    session: u64,
    id: TransactionLockId,
}

impl TransactionLock {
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

impl RowLockManager {
    fn own_transaction_lock(
        self: &Arc<Self>,
        session: u64,
        id: TransactionLockId,
    ) -> Result<TransactionLock, SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .try_claim(session, &[native_claim(id)])
                .map_err(SQLError::Internal)?
                .map_err(|_| {
                    SQLError::Internal(format!("transaction identity {id:?} is already active"))
                })?;
        }
        Ok(TransactionLock {
            manager: Arc::clone(self),
            session,
            id,
        })
    }

    /// A nested statement joins its backend's current virtual transaction. The last owner ends it.
    pub fn begin_virtual_transaction(
        self: &Arc<Self>,
        session: u64,
    ) -> Result<Arc<TransactionLock>, SQLError> {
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
        let active = Arc::new(self.own_transaction_lock(session, TransactionLockId::Virtual(id))?);
        backend.local = local;
        backend.active = Arc::downgrade(&active);
        Ok(active)
    }

    /// Claim the XID allocated for a tuple version or row mark at this transaction level.
    pub fn assign_transaction_id(
        self: &Arc<Self>,
        session: u64,
    ) -> Result<TransactionLock, SQLError> {
        let xid = self.allocate_transaction_xid()?;
        let mut state = self.state.lock();
        let backend = state
            .backends
            .get_mut(&session)
            .ok_or_else(|| SQLError::Internal("transaction backend is not registered".into()))?;
        let lock = self.own_transaction_lock(session, TransactionLockId::Assigned(xid))?;
        backend.assigned.insert(xid);
        Ok(lock)
    }

    /// Take the transaction part of the heavyweight lock snapshot across all live SQL backends.
    pub fn transaction_locks(&self) -> Result<Vec<(i32, TransactionLockId)>, SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            return coordinator.transaction_locks().map_err(SQLError::Internal);
        }
        let state = self.state.lock();
        let mut locks = Vec::new();
        for backend in state.backends.values() {
            if backend.active.strong_count() != 0 {
                locks.push((
                    backend.pid,
                    TransactionLockId::Virtual(VirtualTransactionId {
                        backend: backend.number,
                        local: backend.local,
                    }),
                ));
            }
            locks.extend(
                backend
                    .assigned
                    .iter()
                    .map(|&xid| (backend.pid, TransactionLockId::Assigned(xid))),
            );
        }
        Ok(locks)
    }
}

impl Drop for TransactionLock {
    fn drop(&mut self) {
        let mut state = self.manager.state.lock();
        if let Ok(Some(coordinator)) = self.manager.coordinator() {
            coordinator.release(self.session, &[native_claim(self.id)]);
        }
        if let Some(backend) = state.backends.get_mut(&self.session) {
            match self.id {
                TransactionLockId::Assigned(xid) => {
                    backend.assigned.remove(&xid);
                }
                TransactionLockId::Virtual(id) if backend.local == id.local => {
                    backend.active = Weak::new();
                }
                TransactionLockId::Virtual(_) => {}
            }
        }
    }
}
