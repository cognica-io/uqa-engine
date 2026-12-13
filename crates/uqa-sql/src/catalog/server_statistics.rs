//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Procedure signatures shared by server statistics views and direct calls.

use super::record_function::fields::{record, Fields};
use crate::ColumnType;

pub(super) type ReportFields = Fields<fn() -> &'static [ColumnType]>;

/// The PID-specific reports have the same OUT columns as their server totals.
macro_rules! paired_reports {
    ($all:ident, $oid:literal, $name:literal; $backend:ident, $backend_oid:literal, $backend_name:literal; $($field:literal => $ty:ident),+ $(,)?) => {
        pub(super) const $all: ReportFields = record!(from_oids $oid, $name; $($field => $ty),+);
        pub(super) const $backend: ReportFields = {
            use super::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType};
            const PID: i64 = OperandType::Int4 as i64;
            const NAMES: &[&str] = &["backend_pid", $($field),+];
            const MODES: [&str; NAMES.len()] = {
                let mut modes = ["o"; NAMES.len()];
                modes[0] = "i";
                modes
            };
            Fields {
                routine: BuiltinRoutineIdentity {oid:$backend_oid,name:$backend_name,kind:'f',argument_types:&[PID]},
                names:NAMES,
                types:$all.types,
                oids:&[PID, $(OperandType::$ty as i64),+],
                modes:&MODES,
            }
        };
    };
}

pub(super) const SLRU: ReportFields = record!(from_oids 2306, "pg_stat_get_slru";
    "name" => Text,
    "blks_zeroed" => Int8,
    "blks_hit" => Int8,
    "blks_read" => Int8,
    "blks_written" => Int8,
    "blks_exists" => Int8,
    "flushes" => Int8,
    "truncates" => Int8,
    "stats_reset" => TimestampTz,
);

pub(super) const RECOVERY_PREFETCH: ReportFields = record!(from_oids 6248, "pg_stat_get_recovery_prefetch";
    "stats_reset" => TimestampTz,
    "prefetch" => Int8,
    "hit" => Int8,
    "skip_init" => Int8,
    "skip_new" => Int8,
    "skip_fpw" => Int8,
    "skip_rep" => Int8,
    "wal_distance" => Int4,
    "block_distance" => Int4,
    "io_depth" => Int4,
);

pub(super) const ARCHIVER: ReportFields = record!(from_oids 3195, "pg_stat_get_archiver";
    "archived_count" => Int8,
    "last_archived_wal" => Text,
    "last_archived_time" => TimestampTz,
    "failed_count" => Int8,
    "last_failed_wal" => Text,
    "last_failed_time" => TimestampTz,
    "stats_reset" => TimestampTz,
);

paired_reports!(IO, 6214, "pg_stat_get_io"; BACKEND_IO, 6386, "pg_stat_get_backend_io";
    "backend_type" => Text,
    "object" => Text,
    "context" => Text,
    "reads" => Int8,
    "read_bytes" => Numeric,
    "read_time" => Float8,
    "writes" => Int8,
    "write_bytes" => Numeric,
    "write_time" => Float8,
    "writebacks" => Int8,
    "writeback_time" => Float8,
    "extends" => Int8,
    "extend_bytes" => Numeric,
    "extend_time" => Float8,
    "hits" => Int8,
    "evictions" => Int8,
    "reuses" => Int8,
    "fsyncs" => Int8,
    "fsync_time" => Float8,
    "stats_reset" => TimestampTz,
);

paired_reports!(WAL, 1136, "pg_stat_get_wal"; BACKEND_WAL, 6313, "pg_stat_get_backend_wal";
    "wal_records" => Int8,
    "wal_fpi" => Int8,
    "wal_bytes" => Numeric,
    "wal_buffers_full" => Int8,
    "stats_reset" => TimestampTz,
);

use super::{builtin_routines::BackendFunction as Op, virtual_relations::VirtualRelation};

impl VirtualRelation {
    /// Each getter owns the result type of its projected field.
    pub const fn server_counters(self) -> &'static [(&'static str, Op)] {
        match self {
            Self::PgStatBackgroundWriter => &[
                ("buffers_clean", Op::BackgroundWriterBufferWrittenClean),
                ("maxwritten_clean", Op::BackgroundWriterMaxWrittenClean),
                ("buffers_alloc", Op::BufferAllocations),
                ("stats_reset", Op::BackgroundWriterStatisticsResetTime),
            ],
            Self::PgStatCheckpointer => &[
                ("num_timed", Op::CheckpointerCountTimed),
                ("num_requested", Op::CheckpointerCountRequested),
                ("num_done", Op::CheckpointerCountPerformed),
                ("restartpoints_timed", Op::CheckpointerRestartPointsTimed),
                ("restartpoints_req", Op::CheckpointerRestartPointsRequested),
                ("restartpoints_done", Op::CheckpointerRestartPointsPerformed),
                ("write_time", Op::CheckpointerWriteTime),
                ("sync_time", Op::CheckpointerSyncTime),
                ("buffers_written", Op::CheckpointerBuffersWritten),
                ("slru_written", Op::CheckpointerSLRUWritten),
                ("stats_reset", Op::CheckpointerStatisticsResetTime),
            ],
            _ => &[],
        }
    }
}
