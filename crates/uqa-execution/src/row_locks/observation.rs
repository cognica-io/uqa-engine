//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL backend identity for lock holders and waiters in a database.

use super::RowLockManager;
use crate::catalog::activity::{BackendActivity, BackendActivitySource};
use std::sync::{Arc, Weak};
use uqa_sql::catalog::wait_events::BackendWait;
use uqa_sql::SQLError;

pub(crate) struct BackendActivityRecord {
    pub(crate) pid: i32,
    pub(crate) activity: BackendActivity,
    source: Weak<dyn BackendActivitySource>,
}

impl BackendActivityRecord {
    pub(crate) fn wait_event(&self) -> Option<BackendWait> {
        self.source.upgrade()?.wait_event()
    }
}

pub(crate) type BackendActivityRows = Arc<[BackendActivityRecord]>;

impl RowLockManager {
    /// Bind the lock manager's session number to the SQL backend PID assigned by the database.
    pub fn allocate_backend_session(&self, process_id: i32) -> Result<u64, SQLError> {
        self.register_backend(process_id, None)
    }

    pub fn register_backend_activity<T: BackendActivitySource + 'static>(
        &self,
        process_id: i32,
        source: &Arc<T>,
    ) -> Result<u64, SQLError> {
        let source: Weak<T> = Arc::downgrade(source);
        self.register_backend(process_id, Some(source))
    }

    fn register_backend(
        &self,
        process_id: i32,
        activity: Option<Weak<dyn BackendActivitySource>>,
    ) -> Result<u64, SQLError> {
        let session = self.allocate_session();
        let number = if let Some(coordinator) = self.coordinator()? {
            coordinator
                .register_backend(session, process_id)
                .map_err(SQLError::Internal)?
        } else {
            u32::try_from(session)
                .map_err(|_| SQLError::Internal("backend number exhausted".into()))?
        };
        let mut backend = super::transaction_locks::BackendLocks::new(process_id, number);
        backend.activity = activity;
        self.state.lock().backends.insert(session, backend);
        Ok(session)
    }

    fn virtual_transaction(&self, session: Option<u64>) -> Option<Arc<super::VirtualTransaction>> {
        self.state.lock().backends.get(&session?)?.active.upgrade()
    }

    pub(crate) fn backend_activity(&self, observer: Option<u64>) -> BackendActivityRows {
        let Some(transaction) = self.virtual_transaction(observer) else {
            return self.capture_backend_activity();
        };
        let mut snapshot = transaction.activity_snapshot.lock();
        Arc::clone(snapshot.get_or_insert_with(|| self.capture_backend_activity()))
    }

    pub(crate) fn clear_activity_snapshot(&self, observer: Option<u64>) {
        if let Some(transaction) = self.virtual_transaction(observer) {
            *transaction.activity_snapshot.lock() = None;
        }
    }

    fn capture_backend_activity(&self) -> BackendActivityRows {
        let mut backends: Vec<_> = self
            .state
            .lock()
            .backends
            .values()
            .filter_map(|backend| {
                Some((
                    backend.number,
                    backend.pid,
                    backend.top_level_xid(),
                    backend.snapshots.xmin(),
                    backend.activity.as_ref()?.clone(),
                ))
            })
            .collect();
        // Session state may itself require the lock manager. Release the registry before reading it.
        backends.sort_unstable_by_key(|(number, ..)| *number);
        backends
            .into_iter()
            .filter_map(|(_, pid, xid, xmin, source)| {
                let activity = source.upgrade()?.activity(xid, xmin)?;
                Some(BackendActivityRecord {
                    pid,
                    activity,
                    source,
                })
            })
            .collect()
    }

    /// Retire a backend after its locks have been released. Transaction end keeps its PID registered.
    pub fn unregister_backend_session(&self, session: u64) -> Result<(), SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .unregister_backend(session)
                .map_err(SQLError::Internal)?;
        }
        self.state.lock().backends.remove(&session);
        Ok(())
    }

    pub fn blocking_pids(&self, process_id: i32) -> Result<Vec<i32>, SQLError> {
        let mut pids = if let Some(coordinator) = self.coordinator()? {
            coordinator
                .blocking_backend_pids(process_id)
                .map_err(SQLError::Internal)?
        } else {
            let state = self.state.lock();
            let Some(session) = state
                .backends
                .iter()
                .find_map(|(&session, backend)| (backend.pid == process_id).then_some(session))
            else {
                return Ok(Vec::new());
            };
            state
                .blocking_sessions(session)
                .filter_map(|blocker| state.backends.get(&blocker).map(|b| b.pid))
                .collect()
        };
        pids.sort_unstable();
        pids.dedup();
        Ok(pids)
    }
}
