//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL backend identity for lock holders and waiters in a database.

use super::RowLockManager;
use uqa_sql::SQLError;

impl RowLockManager {
    /// Bind the lock manager's session number to the SQL backend PID assigned by the database.
    pub fn allocate_backend_session(&self, process_id: i32) -> Result<u64, SQLError> {
        let session = self.allocate_session();
        let number = if let Some(coordinator) = self.coordinator()? {
            coordinator
                .register_backend(session, process_id)
                .map_err(SQLError::Internal)?
        } else {
            u32::try_from(session)
                .map_err(|_| SQLError::Internal("backend number exhausted".into()))?
        };
        self.state.lock().backends.insert(
            session,
            super::transaction_locks::BackendLocks::new(process_id, number),
        );
        Ok(session)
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
