//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL backend identity for lock holders and waiters in a database.

use super::RowLockManager;

impl RowLockManager {
    /// Bind the lock manager's session number to the SQL backend PID assigned by the database.
    pub fn allocate_backend_session(&self, process_id: i32) -> u64 {
        let session = self.allocate_session();
        self.state.lock().backend_pids.insert(session, process_id);
        session
    }

    /// Retire a backend after its locks have been released. Transaction end keeps its PID registered.
    pub fn unregister_backend_session(&self, session: u64) {
        self.state.lock().backend_pids.remove(&session);
    }

    pub fn blocking_pids(&self, process_id: i32) -> Vec<i32> {
        let state = self.state.lock();
        let Some((&session, _)) = state
            .backend_pids
            .iter()
            .find(|(_, pid)| **pid == process_id)
        else {
            return Vec::new();
        };
        let mut pids: Vec<_> = state
            .blocking_sessions(session)
            .filter_map(|session| state.backend_pids.get(&session).copied())
            .collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    }
}
