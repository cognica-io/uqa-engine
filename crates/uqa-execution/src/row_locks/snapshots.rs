//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction-ID horizons owned by active statements, fixed-isolation transactions and registered cursors.

use super::activity_publication::BackendActivityPublisher;
use super::transaction_locks::older_xid;
use super::{
    Arc, LockTable, Ordering, RowChangeBaseline, RowLockManager, SQLError, VirtualTransaction,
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
    backend: Option<(Arc<RowLockManager>, u64)>,
    snapshot: Arc<RegisteredTransactionSnapshot>,
}

impl RegisteredTransactionSnapshot {
    /// A reader of an immutable data view retains its original horizon independently of the backend that selected it.
    pub fn activate(self: &Arc<Self>) -> ActiveTransactionSnapshot {
        ActiveTransactionSnapshot {
            backend: None,
            snapshot: Arc::clone(self),
        }
    }
}

impl ActiveTransactionSnapshot {
    pub fn retain(&self) -> Arc<RegisteredTransactionSnapshot> {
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
            .field(
                "session",
                &self.backend.as_ref().map(|(_, session)| *session),
            )
            .field("xmin", &self.snapshot.xmin)
            .finish_non_exhaustive()
    }
}

impl Drop for ActiveTransactionSnapshot {
    fn drop(&mut self) {
        let Some((manager, session)) = &self.backend else {
            return;
        };
        if let Some(backend) = manager.state.lock().backends.get_mut(session) {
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
    active: Vec<Arc<RegisteredTransactionSnapshot>>,
    retained: Arc<RetainedSnapshots>,
}

/// The last statement, transaction or cursor retaining this registration releases its horizon.
pub struct RegisteredTransactionSnapshot {
    xmin: u32,
    retained: Arc<RetainedSnapshots>,
}

impl std::fmt::Debug for RegisteredTransactionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredTransactionSnapshot")
            .field("xmin", &self.xmin)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct RetainedSnapshots {
    xmins: parking_lot::Mutex<SnapshotHorizons>,
    publication: Option<Arc<BackendActivityPublisher>>,
}

#[derive(Default)]
struct SnapshotHorizons {
    counts: std::collections::BTreeMap<u32, usize>,
    oldest: Option<u32>,
}

impl SnapshotHorizons {
    fn register(&mut self, xmin: u32) {
        *self.counts.entry(xmin).or_default() += 1;
        self.oldest = Some(
            self.oldest
                .map_or(xmin, |previous| older_xid(previous, xmin)),
        );
    }

    fn release(&mut self, xmin: u32) {
        let count = self
            .counts
            .get_mut(&xmin)
            .expect("registered snapshot horizon");
        *count -= 1;
        if *count != 0 {
            return;
        }
        self.counts.remove(&xmin);
        if self.oldest == Some(xmin) {
            // Live normal XIDs form a circular interval. Continue above the old minimum, wrapping to the lowest key if necessary.
            self.oldest = self
                .counts
                .range(xmin..)
                .next()
                .or_else(|| self.counts.first_key_value())
                .map(|(&next, _)| next);
        }
    }
}

impl RetainedSnapshots {
    fn update(&self, change: impl FnOnce(&mut SnapshotHorizons)) {
        let mut xmins = self.xmins.lock();
        let previous = xmins.oldest;
        change(&mut xmins);
        if xmins.oldest != previous {
            if let Some(publication) = &self.publication {
                publication.set_xmin(xmins.oldest);
            }
        }
    }
}

impl Drop for RegisteredTransactionSnapshot {
    fn drop(&mut self) {
        self.retained.update(|xmins| xmins.release(self.xmin));
    }
}

impl BackendSnapshots {
    pub(super) fn new(publication: Option<Arc<BackendActivityPublisher>>) -> Self {
        Self {
            active: Vec::new(),
            retained: Arc::new(RetainedSnapshots {
                xmins: parking_lot::Mutex::default(),
                publication,
            }),
        }
    }

    pub(super) fn publication(&self) -> Option<&Arc<BackendActivityPublisher>> {
        self.retained.publication.as_ref()
    }

    pub(super) fn xmin(&self) -> Option<u32> {
        self.retained.xmins.lock().oldest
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
        let snapshot = if let Some(snapshot) = inherited {
            snapshot
        } else {
            let snapshot = match selected {
                Some(snapshot) => snapshot,
                None => self.database_snapshot(&state)?,
            };
            let retained = Arc::clone(&backend.snapshots.retained);
            retained.update(|xmins| xmins.register(snapshot.xmin));
            Arc::new(RegisteredTransactionSnapshot {
                xmin: snapshot.xmin,
                retained,
            })
        };
        let snapshots = &mut state
            .backends
            .get_mut(&session)
            .expect("registered snapshot backend")
            .snapshots;
        snapshots.active.push(Arc::clone(&snapshot));
        let active = ActiveTransactionSnapshot {
            backend: Some((Arc::clone(self), session)),
            snapshot,
        };
        if let Some(transaction) = fixed {
            transaction.retain_first_snapshot(&active);
        }
        Ok(active)
    }
}

#[cfg(test)]
mod tests {
    use super::SnapshotHorizons;
    use crate::row_locks::transaction_locks::FIRST_TRANSACTION_XID;

    #[test]
    fn retained_horizons_release_in_transaction_order_across_wraparound() {
        let first = FIRST_TRANSACTION_XID;
        let last = u32::MAX;
        let mut horizons = SnapshotHorizons::default();
        for xmin in [first + 1, last, first, last, last - 1] {
            horizons.register(xmin);
        }
        assert_eq!(horizons.oldest, Some(last - 1));
        for (released, oldest) in [
            (first, Some(last - 1)),
            (last - 1, Some(last)),
            (last, Some(last)),
            (last, Some(first + 1)),
            (first + 1, None),
        ] {
            horizons.release(released);
            assert_eq!(horizons.oldest, oldest);
        }
    }
}
