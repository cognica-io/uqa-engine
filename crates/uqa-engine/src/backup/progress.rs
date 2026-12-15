//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An independently retained image capture has its own backend registration.

use super::{BackupCapturePhase, BackupCaptureProgress, Engine, SQLError};
use crate::wal_activity::Registration;
use std::sync::Arc;
use uqa_execution::catalog::activity::{BackendConnection, CommandProgress};
use uqa_sql::catalog::backend_progress::{
    base_backup::{Parameter, Phase, COMMAND_NAME, UNKNOWN_SIZE},
    ProgressCommand,
};
use uqa_storage::backup::BackupCaptureObserver;

pub(super) fn observe(engine: &Engine) -> Result<Option<BackupCaptureObserver>, SQLError> {
    let enabled = engine.session.track_activities();
    let mut current = CommandProgress::new(ProgressCommand::BaseBackup, 0);
    current.parameters[Parameter::Phase as usize] = Phase::Initializing as i64;
    current.parameters[Parameter::BackupTotal as usize] = i64::from(UNKNOWN_SIZE);
    let connection = BackendConnection::PhysicalBackup(Arc::default());
    let Some(registration) =
        Registration::start(engine, connection, Some(COMMAND_NAME), Some(current))?
    else {
        return Ok(None);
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
