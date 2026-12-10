//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Progress parameters shared by index creation, its catalog view and the raw backend record.

use super::{
    view::{Column, Output, View},
    ProgressCommand, PARAMETER_COUNT,
};

/// Index build, lock wait and relation scan slots defined by `PostgreSQL` in `commands/progress.h`.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    Command = 0,
    LockersTotal = 3,
    LockersDone,
    CurrentLockerPID,
    IndexOID,
    AccessMethodOID = 8,
    Phase,
    Subphase,
    TuplesTotal,
    TuplesDone,
    PartitionsTotal,
    PartitionsDone,
    BlocksTotal,
    BlocksDone,
}

#[derive(Clone, Copy)]
#[repr(i64)]
pub enum Command {
    Create = 1,
    CreateConcurrently,
    Reindex,
    ReindexConcurrently,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Phase {
    Initializing,
    WaitBeforeBuild,
    Build,
    WaitBeforeValidation,
    ValidateScanIndex,
    ValidateSort,
    ValidateScanTable,
    WaitOldSnapshots,
    WaitBeforeMarkDead,
    WaitBeforeDrop,
}

pub const PHASES: &[(Phase, &str)] = &[
    (Phase::Initializing, "initializing"),
    (Phase::WaitBeforeBuild, "waiting for writers before build"),
    (Phase::Build, "building index"),
    (
        Phase::WaitBeforeValidation,
        "waiting for writers before validation",
    ),
    (Phase::ValidateScanIndex, "index validation: scanning index"),
    (Phase::ValidateSort, "index validation: sorting tuples"),
    (Phase::ValidateScanTable, "index validation: scanning table"),
    (Phase::WaitOldSnapshots, "waiting for old snapshots"),
    (
        Phase::WaitBeforeMarkDead,
        "waiting for readers before marking dead",
    ),
    (Phase::WaitBeforeDrop, "waiting for readers before dropping"),
];

pub fn phase_name(parameters: &[i64; PARAMETER_COUNT]) -> Option<String> {
    let &(phase, label) = PHASES
        .iter()
        .find(|(phase, _)| *phase as i64 == parameters[Parameter::Phase as usize])?;
    if phase == Phase::Build {
        let method = u32::try_from(parameters[Parameter::AccessMethodOID as usize]).ok();
        let step = parameters[Parameter::Subphase as usize];
        if let Some(name) =
            method.and_then(|oid| crate::catalog::access_methods::index_build_phase_name(oid, step))
        {
            return Some(format!("{label}: {name}"));
        }
    }
    Some(label.into())
}

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        let output = match self {
            Self::IndexOID => Output::OID,
            Self::Command => Output::Labels(&[
                (Command::Create as i64, "CREATE INDEX"),
                (
                    Command::CreateConcurrently as i64,
                    "CREATE INDEX CONCURRENTLY",
                ),
                (Command::Reindex as i64, "REINDEX"),
                (Command::ReindexConcurrently as i64, "REINDEX CONCURRENTLY"),
            ]),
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
    command: ProgressCommand::CreateIndex,
    columns: &[
        Column::PID,
        Column::DatabaseOID,
        Column::DatabaseName,
        Column::RelationOID,
        Parameter::IndexOID.column("index_relid"),
        Parameter::Command.column("command"),
        Column::IndexBuildPhase,
        Parameter::LockersTotal.column("lockers_total"),
        Parameter::LockersDone.column("lockers_done"),
        Parameter::CurrentLockerPID.column("current_locker_pid"),
        Parameter::BlocksTotal.column("blocks_total"),
        Parameter::BlocksDone.column("blocks_done"),
        Parameter::TuplesTotal.column("tuples_total"),
        Parameter::TuplesDone.column("tuples_done"),
        Parameter::PartitionsTotal.column("partitions_total"),
        Parameter::PartitionsDone.column("partitions_done"),
    ],
};
