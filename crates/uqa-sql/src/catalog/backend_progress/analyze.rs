//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ANALYZE progress slots and the columns exposed by `pg_stat_progress_analyze`.

use super::{
    view::{Column, Output, View},
    ProgressCommand,
};

/// Slot positions in the ANALYZE command's progress record.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Parameter {
    Phase,
    BlocksTotal,
    BlocksDone,
    ExtendedStatisticsTotal,
    ExtendedStatisticsComputed,
    ChildTablesTotal,
    ChildTablesDone,
    CurrentChildTable,
    DelayTime,
}

#[derive(Clone, Copy)]
#[repr(i64)]
pub enum Phase {
    Initializing,
    AcquireSampleRows,
    AcquireInheritedSampleRows,
    ComputeStatistics,
    ComputeExtendedStatistics,
    Finalize,
}

impl Parameter {
    const fn column(self, name: &'static str) -> Column {
        let output = match self {
            Self::Phase => Output::Labels(&[
                (Phase::Initializing as i64, "initializing"),
                (Phase::AcquireSampleRows as i64, "acquiring sample rows"),
                (
                    Phase::AcquireInheritedSampleRows as i64,
                    "acquiring inherited sample rows",
                ),
                (Phase::ComputeStatistics as i64, "computing statistics"),
                (
                    Phase::ComputeExtendedStatistics as i64,
                    "computing extended statistics",
                ),
                (Phase::Finalize as i64, "finalizing analyze"),
            ]),
            Self::CurrentChildTable => Output::OID,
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
    command: ProgressCommand::Analyze,
    columns: &[
        Column::PID,
        Column::DatabaseOID,
        Column::DatabaseName,
        Column::RelationOID,
        Parameter::Phase.column("phase"),
        Parameter::BlocksTotal.column("sample_blks_total"),
        Parameter::BlocksDone.column("sample_blks_scanned"),
        Parameter::ExtendedStatisticsTotal.column("ext_stats_total"),
        Parameter::ExtendedStatisticsComputed.column("ext_stats_computed"),
        Parameter::ChildTablesTotal.column("child_tables_total"),
        Parameter::ChildTablesDone.column("child_tables_done"),
        Parameter::CurrentChildTable.column("current_child_table_relid"),
        Parameter::DelayTime.column("delay_time"),
    ],
};
