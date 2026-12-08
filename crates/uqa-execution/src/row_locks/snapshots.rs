//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction-ID horizons owned by active statements, fixed-isolation transactions and registered cursors.

use super::transaction_locks::older_xid;
use super::{Arc, Ordering, RowLockManager, SQLError, VirtualTransaction, Weak};

#[derive(Debug)]
pub struct TransactionSnapshot {
    xmin: u32,
}

/// An executing statement exposes its snapshot to nested operations. Registered cursors can retain that snapshot after the statement finishes.
pub struct ActiveTransactionSnapshot {
    manager: Arc<RowLockManager>,
    session: u64,
    snapshot: Arc<TransactionSnapshot>,
}

impl ActiveTransactionSnapshot {
    pub fn retain(&self) -> Arc<TransactionSnapshot> {
        Arc::clone(&self.snapshot)
    }
}

impl std::fmt::Debug for ActiveTransactionSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActiveTransactionSnapshot")
            .field("session", &self.session)
            .field("xmin", &self.snapshot.xmin)
            .finish_non_exhaustive()
    }
}

impl Drop for ActiveTransactionSnapshot {
    fn drop(&mut self) {
        if let Some(backend) = self.manager.state.lock().backends.get_mut(&self.session) {
            let active = &mut backend.snapshots.active;
            if let Some(index) = active
                .iter()
                .rposition(|snapshot| Arc::ptr_eq(snapshot, &self.snapshot))
            {
                active.remove(index);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct BackendSnapshots {
    active: Vec<Arc<TransactionSnapshot>>,
    retained: Vec<Weak<TransactionSnapshot>>,
}

impl BackendSnapshots {
    pub(super) fn xmin(&self) -> Option<u32> {
        self.retained
            .iter()
            .filter_map(Weak::upgrade)
            .map(|snapshot| snapshot.xmin)
            .reduce(older_xid)
    }
}

impl RowLockManager {
    pub fn activate_transaction_snapshot(
        self: &Arc<Self>,
        session: u64,
        fixed: Option<&VirtualTransaction>,
    ) -> Result<ActiveTransactionSnapshot, SQLError> {
        let mut state = self.state.lock();
        let backend = state
            .backends
            .get(&session)
            .ok_or_else(|| SQLError::Internal("snapshot backend is not registered".into()))?;
        let inherited = fixed
            .and_then(|transaction| transaction.fixed_snapshot.get())
            .or_else(|| backend.snapshots.active.last())
            .cloned();
        let snapshot = if let Some(snapshot) = inherited {
            snapshot
        } else {
            let xmin = match self.coordinator()? {
                Some(coordinator) => coordinator
                    .transaction_snapshot_xmin()
                    .map_err(SQLError::Internal)?,
                None => state
                    .backends
                    .values()
                    .filter_map(super::transaction_locks::BackendLocks::top_level_xid)
                    .fold(self.next_transaction_xid.load(Ordering::Relaxed), older_xid),
            };
            let snapshot = Arc::new(TransactionSnapshot { xmin });
            let retained = &mut state
                .backends
                .get_mut(&session)
                .expect("registered snapshot backend")
                .snapshots
                .retained;
            retained.retain(|previous| previous.strong_count() != 0);
            retained.push(Arc::downgrade(&snapshot));
            snapshot
        };
        if let Some(transaction) = fixed {
            transaction
                .fixed_snapshot
                .get_or_init(|| Arc::clone(&snapshot));
        }
        state
            .backends
            .get_mut(&session)
            .expect("registered snapshot backend")
            .snapshots
            .active
            .push(Arc::clone(&snapshot));
        Ok(ActiveTransactionSnapshot {
            manager: Arc::clone(self),
            session,
            snapshot,
        })
    }
}
