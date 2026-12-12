//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An independently retained image capture has its own backend registration.

use super::{BackupCapturePhase, BackupCaptureProgress, Engine, SQLError};
use crate::notifications::BackendProcessID;
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use uqa_execution::{
    catalog::activity::{
        BackendActivity, BackendActivitySource, BackendCommand, BackendConnection, BackendState,
        BackendStatus, CommandProgress,
    },
    row_locks::{BackendActivityPublisher, RowLockManager},
};
use uqa_sql::catalog::{
    backend_progress::{
        base_backup::{Parameter, Phase, COMMAND_NAME, UNKNOWN_SIZE},
        ProgressCommand,
    },
    wait_events::BackendWait,
};
use uqa_storage::backup::BackupCaptureObserver;

struct Sender {
    status: Mutex<BackendStatus>,
    application_name: Arc<str>,
    publication: OnceLock<Arc<BackendActivityPublisher>>,
}

impl BackendActivitySource for Sender {
    fn bind_publication(&self, publication: Option<Arc<BackendActivityPublisher>>) {
        if let Some(publication) = publication {
            let status = self.status.lock();
            publication.report(&status, None);
            publication.set_application_name(&self.application_name);
            self.publication
                .set(publication)
                .unwrap_or_else(|_| unreachable!("one publication per sender"));
        }
    }

    fn activity(
        &self,
        transaction_id: Option<u32>,
        snapshot_xmin: Option<u32>,
    ) -> Option<BackendActivity> {
        Some(BackendActivity {
            status: self.status.lock().clone(),
            application_name: self.application_name.clone(),
            transaction_id,
            snapshot_xmin,
        })
    }

    fn wait_event(&self) -> Option<BackendWait> {
        None
    }
}

struct Registration {
    sender: Arc<Sender>,
    locks: Arc<RowLockManager>,
    session: u64,
    pid: BackendProcessID,
    statistics: Arc<crate::statistics::StatisticsCoordinator>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.statistics
            .cumulative
            .unregister_sender(self.pid.get(), self.session);
        let _ = self.locks.unregister_backend_session(self.session);
    }
}

impl Registration {
    fn update(&self, progress: CommandProgress) {
        let mut status = self.sender.status.lock();
        if let Some(stored) = status.command.progress.as_mut() {
            *Arc::make_mut(stored) = progress;
            if let Some(publication) = self.sender.publication.get() {
                publication.set_progress(Some(progress));
            }
        }
    }
}

pub(super) fn observe(engine: &Engine) -> Result<Option<BackupCaptureObserver>, SQLError> {
    let Some(caller) = engine.session.activity(None, None) else {
        return Ok(None);
    };
    let pid = BackendProcessID::new();
    if let Some(database_pid) = engine.notification_hub.allocate_backend_process_id()? {
        pid.install(database_pid);
    }
    let now = uqa_core::clock_timestamp_micros();
    let mut command = BackendCommand::connected(now);
    let enabled = engine.session.track_activities();
    command.report(
        if enabled {
            BackendState::Active
        } else {
            BackendState::Disabled
        },
        now,
        None,
        Some((COMMAND_NAME, engine.session.activity_query_bytes())),
    );
    let mut current = CommandProgress::new(ProgressCommand::BaseBackup, 0);
    current.parameters[Parameter::Phase as usize] = Phase::Initializing as i64;
    current.parameters[Parameter::BackupTotal as usize] = i64::from(UNKNOWN_SIZE);
    command.progress = enabled.then(|| Arc::new(current));
    let connection = BackendConnection::PhysicalBackup(Arc::default());
    let kind = connection.kind();
    let sender = Arc::new(Sender {
        status: Mutex::new(BackendStatus {
            authenticated: caller.status.authenticated,
            backend_start: now,
            command,
            connection,
        }),
        application_name: caller.application_name,
        publication: OnceLock::new(),
    });
    let locks = Arc::clone(&engine.row_locks);
    let session = locks.register_backend_activity(pid.get(), &sender)?;
    engine
        .statistics
        .cumulative
        .register_sender(pid.get(), session, kind);
    let registration = Registration {
        sender,
        locks,
        session,
        pid,
        statistics: Arc::clone(&engine.statistics),
    };
    Ok(Some(Box::new(move |capture: BackupCaptureProgress| {
        if enabled {
            let mut next = current;
            next.parameters[Parameter::Phase as usize] = Phase::StreamingFiles as i64;
            // Each repository operation captures one database image into its own object stream.
            next.parameters[Parameter::TablespacesTotal as usize] = 1;
            next.parameters[Parameter::TablespacesStreamed as usize] = i64::from(matches!(
                capture.phase,
                BackupCapturePhase::Verifying | BackupCapturePhase::Prepared
            ));
            next.parameters[Parameter::BackupStreamed as usize] =
                capture.image.written_object_bytes.cast_signed();
            if current != next {
                registration.update(next);
                current = next;
            }
        }
    })))
}
