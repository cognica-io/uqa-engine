//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Heap rewrite progress shared by CLUSTER and VACUUM FULL.

use super::{
    view::{Column, Output, View},
    ProgressCommand,
};

/// Backend progress slots in the `PostgreSQL` header `commands/progress.h`.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    Command,
    Phase,
    IndexOID,
    TuplesScanned,
    TuplesWritten,
    BlocksTotal,
    BlocksScanned,
    IndexesRebuilt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum Command {
    Cluster = 1,
    VacuumFull,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum Phase {
    Initializing,
    SequentialScan,
    IndexScan,
    SortTuples,
    WriteHeap,
    SwapFiles,
    RebuildIndex,
    FinalCleanup,
}

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        let output = match self {
            Self::Command => Output::Labels(&[
                (Command::Cluster as i64, "CLUSTER"),
                (Command::VacuumFull as i64, "VACUUM FULL"),
            ]),
            Self::Phase => Output::Labels(&[
                (Phase::Initializing as i64, "initializing"),
                (Phase::SequentialScan as i64, "seq scanning heap"),
                (Phase::IndexScan as i64, "index scanning heap"),
                (Phase::SortTuples as i64, "sorting tuples"),
                (Phase::WriteHeap as i64, "writing new heap"),
                (Phase::SwapFiles as i64, "swapping relation files"),
                (Phase::RebuildIndex as i64, "rebuilding index"),
                (Phase::FinalCleanup as i64, "performing final cleanup"),
            ]),
            Self::IndexOID => Output::OID,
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
    command: ProgressCommand::Cluster,
    columns: &[
        Column::PID,
        Column::DatabaseOID,
        Column::DatabaseName,
        Column::RelationOID,
        Parameter::Command.column("command"),
        Parameter::Phase.column("phase"),
        Parameter::IndexOID.column("cluster_index_relid"),
        Parameter::TuplesScanned.column("heap_tuples_scanned"),
        Parameter::TuplesWritten.column("heap_tuples_written"),
        Parameter::BlocksTotal.column("heap_blks_total"),
        Parameter::BlocksScanned.column("heap_blks_scanned"),
        Parameter::IndexesRebuilt.column("index_rebuild_count"),
    ],
};
