//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Detached backend registrations shared by physical backups and WAL workers.

use crate::notifications::BackendProcessID;
use crate::{ClientConnection, Engine, SQLError};
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use uqa_execution::catalog::{
    activity::wal::{WALReceiverProgress, WALReceiverSource, WALSenderProgress},
    replication_slots,
};
use uqa_execution::{
    catalog::activity::{
        BackendActivity, BackendActivitySource, BackendCommand, BackendConnection, BackendState,
        BackendStatus, CommandProgress,
    },
    row_locks::{BackendActivityPublisher, RowLockManager},
};
use uqa_sql::catalog::wait_events::BackendWait;

struct Worker {
    status: Mutex<BackendStatus>,
    application_name: Arc<str>,
    publication: OnceLock<Arc<BackendActivityPublisher>>,
}

impl BackendActivitySource for Worker {
    fn bind_publication(
        &self,
        publication: Option<Arc<BackendActivityPublisher>>,
    ) -> Result<(), SQLError> {
        if let Some(publication) = publication {
            let status = self.status.lock();
            publication.report_worker(&status, Arc::clone(&self.application_name))?;
            self.publication
                .set(publication)
                .unwrap_or_else(|_| unreachable!("one publication per worker"));
        }
        Ok(())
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

pub(crate) struct Registration {
    sender: Arc<Worker>,
    locks: Arc<RowLockManager>,
    session: u64,
    pid: BackendProcessID,
    statistics: Arc<crate::statistics::StatisticsCoordinator>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.statistics
            .cumulative
            .unregister_worker_backend(self.pid.get(), self.session);
        self.locks.retire_worker(self.session, self.sender.clone());
    }
}

// Only local backup workers publish incremental command progress.
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
impl Registration {
    pub(crate) fn update(&self, progress: CommandProgress) {
        let mut status = self.sender.status.lock();
        if let Some(stored) = status.command.progress.as_mut() {
            *Arc::make_mut(stored) = progress;
            if let Some(publication) = self.sender.publication.get() {
                publication.set_progress(Some(progress));
            }
        }
    }
}

impl Registration {
    pub(crate) fn start(
        engine: &Engine,
        connection: BackendConnection,
        command_name: Option<&str>,
        progress: Option<CommandProgress>,
    ) -> Result<Option<Self>, SQLError> {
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
            command_name.map(|name| (name, engine.session.activity_query_bytes())),
        );

        command.progress = progress.filter(|_| enabled).map(Arc::new);
        let kind = connection.kind();
        let sender = Arc::new(Worker {
            status: Mutex::new(BackendStatus {
                authenticated: connection.client().and(caller.status.authenticated),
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
            .register_worker_backend(pid.get(), session, kind);
        let registration = Registration {
            sender,
            locks,
            session,
            pid,
            statistics: Arc::clone(&engine.statistics),
        };
        Ok(Some(registration))
    }

    fn worker(engine: &Engine, connection: BackendConnection) -> Result<Self, SQLError> {
        Self::start(engine, connection, None, None)?
            .ok_or_else(|| SQLError::Internal("missing WAL worker session".into()))
    }

    fn publish(&self, update: impl FnOnce(&mut BackendConnection)) -> Result<(), SQLError> {
        let mut status = self.sender.status.lock();
        let mut next = status.clone();
        update(&mut next.connection);
        if let Some(publication) = self.sender.publication.get() {
            publication.report_worker(&next, Arc::clone(&self.sender.application_name))?;
        }
        *status = next;
        Ok(())
    }
}

/// A live sender. Dropping the handle releases the backend and its slot claim.
pub struct WALSender(Registration);

impl WALSender {
    pub fn pid(&self) -> i32 {
        self.0.pid.get()
    }

    /// Report a decoding event for this sender's logical replication slot.
    pub fn report_decoding(&self, event: crate::ReplicationSlotActivity) -> Result<(), SQLError> {
        let status = self.0.sender.status.lock();
        let BackendConnection::WALSender(sender) = &status.connection else {
            unreachable!("sender registration")
        };
        sender.report_decoding(&self.0.statistics.cumulative, event)
    }

    /// Publish one coherent set of outgoing and acknowledged WAL positions.
    pub fn progress(&self, progress: WALSenderProgress) -> Result<(), SQLError> {
        self.0.publish(|connection| {
            let BackendConnection::WALSender(sender) = connection else {
                unreachable!("sender registration")
            };
            Arc::make_mut(sender).progress = progress;
        })
    }
}

/// The database's receive worker. Dropping the handle retires its report.
pub struct WALReceiver(Registration);

impl WALReceiver {
    pub fn pid(&self) -> i32 {
        self.0.pid.get()
    }

    pub fn progress(&self, progress: WALReceiverProgress) -> Result<(), SQLError> {
        self.0.publish(|connection| {
            let BackendConnection::WALReceiver(receiver) = connection else {
                unreachable!("receiver registration")
            };
            Arc::make_mut(receiver).progress = progress;
        })
    }
}

impl Engine {
    /// Register an outgoing worker for a transport owned by the embedding application.
    pub fn start_wal_sender(
        &self,
        client: ClientConnection,
        slot: Option<&str>,
    ) -> Result<WALSender, SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            replication_slots::register_sender(
                &engine.catalog_execution(),
                client,
                slot,
                |connection| Registration::worker(engine, connection).map(WALSender),
            )
        })
    }

    /// Register the single incoming worker and its public connection attributes.
    pub fn start_wal_receiver(&self, source: WALReceiverSource) -> Result<WALReceiver, SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            replication_slots::register_receiver(
                &engine.catalog_execution(),
                source,
                |connection| Registration::worker(engine, connection).map(WALReceiver),
            )
        })
    }
}
