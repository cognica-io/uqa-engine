//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish a session's status through the database's protected coordination store.

use super::cross_process::{row_claim, ClaimIdentity, FileLockCoordinator, RowByte};
use crate::catalog::activity::{BackendStatus, CommandProgress};
use parking_lot::Mutex;
use std::sync::Arc;
use uqa_sql::catalog::wait_events::BackendWait;
use uqa_sql::SQLError;

#[derive(Clone, Copy)]
pub(super) struct BackendIdentity {
    pub(super) number: u32,
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(super) owner: super::cross_process::BackendOwner,
}

#[derive(Clone, Copy)]
pub(super) enum StatusField {
    Command,
    Application,
    Wait,
    Horizon,
    Progress,
}

#[derive(Default)]
pub(super) struct PublishedStatus {
    pub(super) command: Option<Vec<u8>>,
    pub(super) application: Arc<str>,
    pub(super) wait: Option<BackendWait>,
    pub(super) xmin: Option<u32>,
    pub(super) progress: Option<CommandProgress>,
    ready: bool,
    error: Option<String>,
    retired: bool,
}

/// A backend holds its native status claim while other processes can read its last successful publication.
pub struct BackendActivityPublisher {
    coordinator: Arc<FileLockCoordinator>,
    session: u64,
    number: u32,
    status: Mutex<PublishedStatus>,
}

impl BackendActivityPublisher {
    pub(super) fn new(coordinator: Arc<FileLockCoordinator>, session: u64, number: u32) -> Self {
        Self {
            coordinator,
            session,
            number,
            status: Mutex::default(),
        }
    }

    fn claim(&self) -> super::cross_process::ByteClaim {
        row_claim(
            ClaimIdentity::BackendActivity(self.number),
            RowByte::Row,
            true,
        )
    }

    fn write(
        &self,
        field: StatusField,
        update: impl FnOnce(&mut PublishedStatus) -> Result<bool, String>,
    ) {
        let mut status = self.status.lock();
        if status.retired {
            return;
        }
        let result = update(&mut status).and_then(|changed| {
            if !changed && status.error.is_none() {
                return Ok(());
            }
            if status.command.is_none() {
                return Ok(());
            }
            let field = if status.ready {
                field
            } else {
                self.coordinator
                    .try_claim(self.session, &[self.claim()])?
                    .map_err(|_| "backend activity slot is already published".to_owned())?;
                status.ready = true;
                StatusField::Command
            };
            self.coordinator
                .store_backend_activity(self.number, self.session, field, &status)
        });
        if result.is_err() && status.ready {
            self.coordinator.release(self.session, &[self.claim()]);
            status.ready = false;
        }
        status.error = result.err();
    }

    pub fn report(&self, activity: &BackendStatus, wait: Option<BackendWait>) {
        self.write(StatusField::Command, |status| {
            status.command = Some(serde_json::to_vec(activity).map_err(|error| error.to_string())?);
            status.wait = wait;
            status.progress = activity.command.progress.as_deref().copied();
            Ok(true)
        });
    }

    pub fn set_wait(&self, event: Option<BackendWait>) {
        self.write(StatusField::Wait, |status| {
            Ok(std::mem::replace(&mut status.wait, event) != event)
        });
    }

    pub fn set_progress(&self, progress: Option<CommandProgress>) {
        self.write(StatusField::Progress, |status| {
            Ok(std::mem::replace(&mut status.progress, progress) != progress)
        });
    }

    pub fn set_application_name(&self, name: &str) {
        self.write(StatusField::Application, |status| {
            if status.application.as_ref() == name {
                return Ok(false);
            }
            status.application = name.into();
            Ok(true)
        });
    }

    pub(super) fn set_xmin(&self, xmin: Option<u32>) {
        self.write(StatusField::Horizon, |status| {
            Ok(std::mem::replace(&mut status.xmin, xmin) != xmin)
        });
    }

    pub(super) fn check(&self) -> Result<(), SQLError> {
        self.status
            .lock()
            .error
            .as_ref()
            .map_or(Ok(()), |message| Err(SQLError::Internal(message.clone())))
    }

    pub(super) fn retire(&self) {
        let mut status = self.status.lock();
        status.retired = true;
        if status.ready {
            self.coordinator.release(self.session, &[self.claim()]);
            status.ready = false;
        }
    }
}
