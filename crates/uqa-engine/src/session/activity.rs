//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Report the command that owns the session and read its login and transaction state.

use crate::state::SessionContext;
use uqa_execution::catalog::activity::{
    BackendActivity, BackendActivitySource, BackendConnection, BackendState,
};
use uqa_sql::catalog::wait_events::BackendWait;

struct SessionWait<'a> {
    state: &'a parking_lot::Mutex<Option<BackendWait>>,
    previous: Option<BackendWait>,
}

impl Drop for SessionWait<'_> {
    fn drop(&mut self) {
        *self.state.lock() = self.previous;
    }
}

impl SessionContext {
    pub(crate) fn with_activity_wait<T>(
        &self,
        event: BackendWait,
        operation: impl FnOnce() -> T,
    ) -> T {
        let _wait = SessionWait {
            state: &self.activity_wait,
            previous: self.activity_wait.lock().replace(event),
        };
        operation()
    }

    pub(crate) fn report_activity(
        &self,
        state: BackendState,
        now: i64,
        transaction_start: Option<i64>,
        query: Option<&str>,
    ) {
        let awaiting_client = state.awaits_command()
            && matches!(
                self.activity_connection.read().as_ref(),
                Some(BackendConnection::Client(_))
            );
        *self.activity_wait.lock() =
            awaiting_client.then_some(uqa_sql::catalog::wait_events::BackendWait::ClientRead);
        let state = if self.track_activities() {
            state
        } else {
            BackendState::Disabled
        };
        let query = query.map(|sql| (sql, self.activity_query_bytes()));
        self.command_activity
            .lock()
            .report(state, now, transaction_start, query);
    }
}

impl BackendActivitySource for SessionContext {
    fn activity(
        &self,
        transaction_id: Option<u32>,
        snapshot_xmin: Option<u32>,
    ) -> Option<BackendActivity> {
        if !self.closure.is_open() {
            return None;
        }
        let connection = self.activity_connection.read().clone()?;
        let command = self.command_activity.lock().clone();
        let authenticated = match connection {
            BackendConnection::Client(_) => {
                Some(self.state.read().authorization.authenticated().identity())
            }
            BackendConnection::AutomaticAnalyze => None,
        };
        Some(BackendActivity {
            authenticated,
            application_name: self.setting("application_name").into(),
            backend_start: self.backend_started_at_micros,
            transaction_id,
            snapshot_xmin,
            command,
            connection,
        })
    }

    fn wait_event(&self) -> Option<uqa_sql::catalog::wait_events::BackendWait> {
        if self.closure.is_open() {
            *self.activity_wait.lock()
        } else {
            None
        }
    }
}
