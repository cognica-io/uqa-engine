//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Report the command that owns the session and read its login and transaction state.

use crate::state::SessionContext;
use uqa_execution::catalog::activity::{
    BackendActivity, BackendActivitySource, BackendConnection, BackendState, BackendStatus,
};
use uqa_sql::catalog::wait_events::BackendWait;

struct SessionWait<'a> {
    session: &'a SessionContext,
    previous: Option<BackendWait>,
}

impl Drop for SessionWait<'_> {
    fn drop(&mut self) {
        self.session.replace_activity_wait(self.previous);
    }
}

impl SessionContext {
    fn replace_activity_wait(&self, event: Option<BackendWait>) -> Option<BackendWait> {
        let mut wait = self.activity_wait.lock();
        if let Some(publication) = self.state.activity_publisher() {
            publication.set_wait(event);
        }
        std::mem::replace(&mut *wait, event)
    }

    fn backend_status(&self) -> Option<BackendStatus> {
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
        Some(BackendStatus {
            authenticated,
            backend_start: self.backend_started_at_micros,
            command,
            connection,
        })
    }

    pub(crate) fn publish_activity(&self) {
        let publication = self.state.activity_publisher();
        if let Some(publication) = publication {
            if let Some(activity) = self.backend_status() {
                publication.report(&activity, *self.activity_wait.lock());
            }
        }
    }

    pub(crate) fn refresh_application_default(&self) {
        if self.state.activity_publisher().is_some() {
            self.state
                .set_activity_reset(self.reset_setting(application_parameter()));
        }
    }

    pub(crate) fn with_activity_wait<T>(
        &self,
        event: BackendWait,
        operation: impl FnOnce() -> T,
    ) -> T {
        let _wait = SessionWait {
            session: self,
            previous: self.replace_activity_wait(Some(event)),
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
        self.publish_activity();
    }
}

impl BackendActivitySource for SessionContext {
    fn bind_publication(
        &self,
        publication: Option<std::sync::Arc<uqa_execution::row_locks::BackendActivityPublisher>>,
    ) {
        let parameter = application_parameter();
        self.state
            .bind_activity(publication, parameter.name, self.reset_setting(parameter));
        self.publish_activity();
    }

    fn activity(
        &self,
        transaction_id: Option<u32>,
        snapshot_xmin: Option<u32>,
    ) -> Option<BackendActivity> {
        Some(BackendActivity {
            status: self.backend_status()?,
            application_name: self.setting(application_parameter().name).into(),
            transaction_id,
            snapshot_xmin,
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

fn application_parameter(
) -> &'static uqa_sql::semantics::parameters::definition::ParameterDefinition {
    uqa_sql::semantics::parameters::catalog::find_parameter("application_name")
        .expect("defined application name")
}
