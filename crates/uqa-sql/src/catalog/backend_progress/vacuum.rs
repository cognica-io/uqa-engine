//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Progress record and catalog projection for plain `VACUUM` in `PostgreSQL`.

use super::{
    view::{Column, Output, View},
    ProgressCommand,
};

/// Slots in the backend progress record, in the order declared by `PostgreSQL` in `commands/progress.h`.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    Phase,
    HeapBlocksTotal,
    HeapBlocksScanned,
    HeapBlocksVacuumed,
    IndexVacuumCount,
    MaxDeadTupleBytes,
    DeadTupleBytes,
    DeadItemIDs,
    IndexesTotal,
    IndexesProcessed,
    DelayTime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum Phase {
    Initializing,
    ScanHeap,
    VacuumIndexes,
    VacuumHeap,
    CleanUpIndexes,
    TruncateHeap,
    FinalCleanup,
}

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        let output = match self {
            Self::Phase => Output::Labels(&[
                (Phase::Initializing as i64, "initializing"),
                (Phase::ScanHeap as i64, "scanning heap"),
                (Phase::VacuumIndexes as i64, "vacuuming indexes"),
                (Phase::VacuumHeap as i64, "vacuuming heap"),
                (Phase::CleanUpIndexes as i64, "cleaning up indexes"),
                (Phase::TruncateHeap as i64, "truncating heap"),
                (Phase::FinalCleanup as i64, "performing final cleanup"),
            ]),
            Self::DelayTime => Output::Milliseconds,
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
    command: ProgressCommand::Vacuum,
    columns: &[
        Column::PID,
        Column::DatabaseOID,
        Column::DatabaseName,
        Column::RelationOID,
        Parameter::Phase.column("phase"),
        Parameter::HeapBlocksTotal.column("heap_blks_total"),
        Parameter::HeapBlocksScanned.column("heap_blks_scanned"),
        Parameter::HeapBlocksVacuumed.column("heap_blks_vacuumed"),
        Parameter::IndexVacuumCount.column("index_vacuum_count"),
        Parameter::MaxDeadTupleBytes.column("max_dead_tuple_bytes"),
        Parameter::DeadTupleBytes.column("dead_tuple_bytes"),
        Parameter::DeadItemIDs.column("num_dead_item_ids"),
        Parameter::IndexesTotal.column("indexes_total"),
        Parameter::IndexesProcessed.column("indexes_processed"),
        Parameter::DelayTime.column("delay_time"),
    ],
};
