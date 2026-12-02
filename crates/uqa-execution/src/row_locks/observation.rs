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
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .register_backend(session, process_id)
                .map_err(SQLError::Internal)?;
        }
        self.state.lock().backend_pids.insert(session, process_id);
        Ok(session)
    }

    /// Retire a backend after its locks have been released. Transaction end keeps its PID registered.
    pub fn unregister_backend_session(&self, session: u64) -> Result<(), SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .unregister_backend(session)
                .map_err(SQLError::Internal)?;
        }
        self.state.lock().backend_pids.remove(&session);
        Ok(())
    }

    pub fn blocking_pids(&self, process_id: i32) -> Result<Vec<i32>, SQLError> {
        let state = self.state.lock();
        let local = state
            .backend_pids
            .iter()
            .find_map(|(&session, &pid)| (pid == process_id).then_some(session));
        let mut pids = Vec::new();
        if let Some(session) = local {
            if !state.waiting.contains_key(&session)
                && state.waiting_relations.for_session(session).is_none()
            {
                return Ok(pids);
            }
            pids.extend(
                state
                    .blocking_sessions(session)
                    .filter_map(|blocker| state.backend_pids.get(&blocker).copied()),
            );
        }
        drop(state);
        if let Some(coordinator) = self.coordinator()? {
            pids.extend(
                coordinator
                    .blocking_backend_pids(process_id)
                    .map_err(SQLError::Internal)?,
            );
        }
        pids.sort_unstable();
        pids.dedup();
        Ok(pids)
    }
}
