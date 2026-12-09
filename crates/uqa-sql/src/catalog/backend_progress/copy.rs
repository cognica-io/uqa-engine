//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The COPY progress parameters and the corresponding columns of `pg_stat_progress_copy`.

use super::{
    view::{Column, Output, View},
    ProgressCommand,
};
use crate::copy::CopyDirection;

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    BytesProcessed,
    BytesTotal,
    TuplesProcessed,
    TuplesExcluded,
    Command,
    Type,
    TuplesSkipped,
}

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        const COMMANDS: &[(i64, &str)] = &[
            (CopyDirection::From.progress_code(), "COPY FROM"),
            (CopyDirection::To.progress_code(), "COPY TO"),
        ];
        let output = match self {
            Self::Command => Output::Labels(COMMANDS),
            Self::Type => {
                Output::Labels(&[(1, "FILE"), (2, "PROGRAM"), (PIPE, "PIPE"), (4, "CALLBACK")])
            }
            _ => Output::Counter,
        };
        Column::Parameter {
            name,
            index: self as usize,
            output,
        }
    }
}

/// The frontend pipe used for SQL STDIN and STDOUT.
pub const PIPE: i64 = 3;

impl CopyDirection {
    pub const fn progress_code(self) -> i64 {
        match self {
            Self::From => 1,
            Self::To => 2,
        }
    }
}

pub const VIEW: View = View {
    command: ProgressCommand::Copy,
    columns: &[
        Column::PID,
        Column::DatabaseOID,
        Column::DatabaseName,
        Column::RelationOID,
        Parameter::Command.column("command"),
        Parameter::Type.column("type"),
        Parameter::BytesProcessed.column("bytes_processed"),
        Parameter::BytesTotal.column("bytes_total"),
        Parameter::TuplesProcessed.column("tuples_processed"),
        Parameter::TuplesExcluded.column("tuples_excluded"),
        Parameter::TuplesSkipped.column("tuples_skipped"),
    ],
};
