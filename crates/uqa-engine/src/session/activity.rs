//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Report the command that owns the session and read its login and transaction state.

use crate::state::SessionContext;
use std::sync::Arc;
use uqa_execution::catalog::activity::CommandProgress;
use uqa_execution::catalog::activity::{
    BackendActivity, BackendActivitySource, BackendConnection, BackendState, BackendStatus,
};
use uqa_sql::catalog::backend_progress::copy::Parameter;
use uqa_sql::catalog::wait_events::BackendWait;

struct SessionCopy<'a>(&'a SessionContext);

impl SessionContext {
    fn replace_progress(&self, value: Option<CommandProgress>) {
        let mut command = self.command_activity.lock();
        command.progress = value.map(Arc::new);
        if let Some(publication) = self.state.activity_publisher() {
            publication.set_progress(value);
        }
    }

    pub(crate) fn begin_copy_progress(
        &self,
        direction: uqa_sql::copy::CopyDirection,
        relation: Option<u32>,
    ) -> Option<Box<dyn uqa_execution::copy::CopyProgress + '_>> {
        if !self.track_activities() || self.activity_connection.read().is_none() {
            return None;
        }
        self.replace_progress(Some(CommandProgress::copy(direction, relation)));
        Some(Box::new(SessionCopy(self)))
    }
}

impl SessionCopy<'_> {
    fn update(&self, update: impl FnOnce(&mut CommandProgress)) {
        let mut command = self.0.command_activity.lock();
        if let Some(progress) = command.progress.as_mut() {
            let progress = Arc::make_mut(progress);
            update(progress);
            if let Some(publication) = self.0.state.activity_publisher() {
                publication.set_progress(Some(*progress));
            }
        }
    }
}

impl uqa_execution::copy::CopyProgress for SessionCopy<'_> {
    fn received(&self, bytes: usize) {
        self.update(|progress| {
            let processed = &mut progress.parameters[Parameter::BytesProcessed as usize];
            *processed = processed.wrapping_add((bytes as u64).cast_signed());
        });
    }
    fn inserted(&self, tuples: u64) {
        self.update(|p| p.parameters[Parameter::TuplesProcessed as usize] = tuples.cast_signed());
    }
    fn sent(&self, bytes: u64, tuples: u64) {
        self.update(|p| {
            p.parameters[Parameter::BytesProcessed as usize] = bytes.cast_signed();
            p.parameters[Parameter::TuplesProcessed as usize] = tuples.cast_signed();
        });
    }
}

impl Drop for SessionCopy<'_> {
    fn drop(&mut self) {
        self.0.replace_progress(None);
    }
}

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
