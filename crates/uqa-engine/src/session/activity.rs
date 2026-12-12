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
use uqa_sql::catalog::wait_events::BackendWait;

pub(super) struct SessionProgress<'a>(&'a SessionContext);

impl SessionContext {
    fn replace_progress(&self, value: Option<CommandProgress>) {
        let mut command = self.command_activity.lock();
        command.progress = value.map(Arc::new);
        if let Some(publication) = self.state.activity_publisher() {
            publication.set_progress(value);
        }
    }

    pub(super) fn begin_progress(&self, progress: CommandProgress) -> Option<SessionProgress<'_>> {
        if !self.track_activities() || self.activity_connection.read().is_none() {
            return None;
        }
        self.replace_progress(Some(progress));
        Some(SessionProgress(self))
    }

    pub(crate) fn begin_copy_progress(
        &self,
        direction: uqa_sql::copy::CopyDirection,
        relation: Option<u32>,
    ) -> Option<Box<dyn uqa_execution::copy::CopyProgress + '_>> {
        Some(Box::new(self.begin_progress(CommandProgress::copy(
            direction, relation,
        ))?))
    }
}

impl SessionProgress<'_> {
    pub(super) fn update(&self, update: impl FnOnce(&mut CommandProgress)) {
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

impl uqa_execution::copy::CopyProgress for SessionProgress<'_> {
    fn received(&self, bytes: usize) {
        self.update(|progress| progress.received_copy_bytes(bytes));
    }
    fn inserted(&self, tuples: u64) {
        self.update(|progress| progress.inserted_copy_rows(tuples));
    }
    fn sent(&self, bytes: u64, tuples: u64) {
        self.update(|progress| progress.sent_copy_record(bytes, tuples));
    }
}

impl Drop for SessionProgress<'_> {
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

    fn with_backend_status<T>(&self, read: impl FnOnce(BackendStatus) -> T) -> Option<T> {
        if !self.closure.is_open() {
            return None;
        }
        let connection = self.activity_connection.read().clone()?;
        let authenticated = match connection {
            BackendConnection::Client(_) | BackendConnection::PhysicalBackup(_) => {
                Some(self.state.read().authorization.authenticated().identity())
            }
            BackendConnection::AutomaticAnalyze => None,
        };
        // Keep the command snapshot ordered with progress updates until its publication finishes.
        let command = self.command_activity.lock();
        Some(read(BackendStatus {
            authenticated,
            backend_start: self.backend_started_at_micros,
            command: command.clone(),
            connection,
        }))
    }

    pub(crate) fn publish_activity(&self) {
        let publication = self.state.activity_publisher();
        if let Some(publication) = publication {
            self.with_backend_status(|activity| {
                publication.report(&activity, *self.activity_wait.lock());
            });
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
        {
            let mut command = self.command_activity.lock();
            self.cumulative.report_activity(&command, now);
            command.report(state, now, transaction_start, query);
        }
        self.publish_activity();
    }
}

impl uqa_core::io_usage::active::BackendIOReporter for SessionContext {
    fn wal(&self, usage: uqa_core::io_usage::WALUsage) {
        self.cumulative.wal(usage);
    }

    fn closed(&self, bytes: u64) {
        self.cumulative.temporary_file_closed(bytes);
    }
}

impl BackendActivitySource for SessionContext {
    fn deadlock_victim(&self) {
        self.cumulative.deadlock_victim();
    }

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
            status: self.with_backend_status(std::convert::identity)?,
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
