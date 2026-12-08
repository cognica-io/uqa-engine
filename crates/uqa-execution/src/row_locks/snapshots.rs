//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction-ID horizons owned by active statements, fixed-isolation transactions and registered cursors.

use super::transaction_locks::older_xid;
use super::{
    Arc, LockTable, Ordering, RowChangeBaseline, RowLockManager, SQLError, VirtualTransaction, Weak,
};

#[derive(Clone, Copy, Debug)]
pub struct TransactionSnapshot {
    xmin: u32,
}

/// The row-change journal position and XID horizon of the same pinned data view.
#[derive(Clone, Debug)]
pub struct TransactionSnapshotBaseline {
    pub row_changes: RowChangeBaseline,
    pub snapshot: TransactionSnapshot,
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

impl VirtualTransaction {
    /// Keep the first accepted snapshot alive through the end of a fixed-isolation transaction.
    pub fn retain_first_snapshot(&self, snapshot: &ActiveTransactionSnapshot) {
        self.fixed_snapshot.get_or_init(|| snapshot.retain());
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
    fn database_snapshot(&self, state: &LockTable) -> Result<TransactionSnapshot, SQLError> {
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
        Ok(TransactionSnapshot { xmin })
    }

    pub(super) fn sample_transaction_snapshot(&self) -> Result<TransactionSnapshot, SQLError> {
        self.database_snapshot(&self.state.lock())
    }

    pub fn activate_transaction_snapshot(
        self: &Arc<Self>,
        session: u64,
        fixed: Option<&VirtualTransaction>,
        selected: Option<TransactionSnapshot>,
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
        let fresh = inherited.is_none();
        let snapshot = if let Some(snapshot) = inherited {
            snapshot
        } else {
            Arc::new(match selected {
                Some(snapshot) => snapshot,
                None => self.database_snapshot(&state)?,
            })
        };
        let snapshots = &mut state
            .backends
            .get_mut(&session)
            .expect("registered snapshot backend")
            .snapshots;
        if fresh {
            snapshots
                .retained
                .retain(|previous| previous.strong_count() != 0);
            snapshots.retained.push(Arc::downgrade(&snapshot));
        }
        snapshots.active.push(Arc::clone(&snapshot));
        let active = ActiveTransactionSnapshot {
            manager: Arc::clone(self),
            session,
            snapshot,
        };
        if let Some(transaction) = fixed {
            transaction.retain_first_snapshot(&active);
        }
        Ok(active)
    }
}
