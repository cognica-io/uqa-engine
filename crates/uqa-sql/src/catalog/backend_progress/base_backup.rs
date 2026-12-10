//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical backup progress slots shared by the capture owner and catalog view.

use super::{
    view::{Column, Output, View},
    ProgressCommand,
};

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    Phase,
    BackupTotal,
    BackupStreamed,
    TablespacesTotal,
    TablespacesStreamed,
}

#[derive(Clone, Copy)]
#[repr(i64)]
pub enum Phase {
    Initializing,
    WaitingForCheckpoint,
    EstimatingSize,
    StreamingFiles,
    WaitingForWALArchiving,
    TransferringWAL,
}

/// A capture without a size estimate reports this sentinel in its raw progress record.
pub const UNKNOWN_SIZE: i32 = -1;

pub const COMMAND_NAME: &str = "BASE_BACKUP";

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        let output = match self {
            Self::Phase => Output::Labels(&[
                (Phase::Initializing as i64, "initializing"),
                (
                    Phase::WaitingForCheckpoint as i64,
                    "waiting for checkpoint to finish",
                ),
                (Phase::EstimatingSize as i64, "estimating backup size"),
                (Phase::StreamingFiles as i64, "streaming database files"),
                (
                    Phase::WaitingForWALArchiving as i64,
                    "waiting for wal archiving to finish",
                ),
                (Phase::TransferringWAL as i64, "transferring wal files"),
            ]),
            Self::BackupTotal => Output::NullableCounter(UNKNOWN_SIZE),
            _ => Output::Counter,
        };
        Column::Parameter {
            name,
            index: self as usize,
            output,
        }
    }
}

pub const VIEW: View = View {
    command: ProgressCommand::BaseBackup,
    columns: &[
        Column::PID,
        Parameter::Phase.column("phase"),
        Parameter::BackupTotal.column("backup_total"),
        Parameter::BackupStreamed.column("backup_streamed"),
        Parameter::TablespacesTotal.column("tablespaces_total"),
        Parameter::TablespacesStreamed.column("tablespaces_streamed"),
    ],
};
