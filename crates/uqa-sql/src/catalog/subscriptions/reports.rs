//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The worker function and view use different column orders. Both read
//! the same field definitions and the view adds the subscription name.

use crate::{
    catalog::{
        builtin_routines::BuiltinRoutineIdentity, operators::OperandType,
        record_function::fields::Fields,
    },
    ColumnType,
};

macro_rules! report {
    ($name:ident, $kind:ident, $oid:literal, $sql:literal,
     [$($field:ident => $label:literal: $ty:ident($operand:ident)),+ $(,)?],
     [$($visible:ident),+ $(,)?]) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $kind { $($field,)+ }

        impl $kind {
            pub const OUTPUT: &'static [Self] = &[$(Self::$field,)+];
            pub const VIEW: &'static [Self] = &[$(Self::$visible,)+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$field => $label,)+ }
            }

            pub const fn column_type(self) -> ColumnType {
                match self { $(Self::$field => ColumnType::$ty,)+ }
            }
        }

        pub(in crate::catalog) const $name: Fields = {
            const INPUT: i64 = OperandType::Oid as i64;
            const NAMES: &[&str] = &[$kind::Subscription.name(), $($label,)+];
            const MODES: [&str; NAMES.len()] = {
                let mut modes = ["o"; NAMES.len()];
                modes[0] = "i";
                modes
            };
            Fields {
                routine: BuiltinRoutineIdentity { oid: $oid, name: $sql, kind: 'f', argument_types: &[INPUT] },
                names: NAMES,
                types: &[$(ColumnType::$ty,)+],
                oids: &[INPUT, $(OperandType::$operand as i64,)+],
                modes: &MODES,
            }
        };
    };
}

report!(WORKERS, WorkerField, 6118, "pg_stat_get_subscription", [
    Subscription => "subid": Oid(Oid),
    Relation => "relid": Oid(Oid),
    PID => "pid": Integer(Int4),
    LeaderPID => "leader_pid": Integer(Int4),
    Received => "received_lsn": LogSequenceNumber(LogSequenceNumber),
    SentAt => "last_msg_send_time": TimestampTz(TimestampTz),
    ReceivedAt => "last_msg_receipt_time": TimestampTz(TimestampTz),
    End => "latest_end_lsn": LogSequenceNumber(LogSequenceNumber),
    EndTime => "latest_end_time": TimestampTz(TimestampTz),
    WorkerType => "worker_type": Text(Text),
], [WorkerType, PID, LeaderPID, Relation, Received, SentAt, ReceivedAt, End, EndTime]);

report!(COUNTERS, CounterField, 6231, "pg_stat_get_subscription_stats", [
    Subscription => "subid": Oid(Oid),
    ApplyError => "apply_error_count": BigInteger(Int8),
    SyncError => "sync_error_count": BigInteger(Int8),
    InsertExists => "confl_insert_exists": BigInteger(Int8),
    UpdateOriginDiffers => "confl_update_origin_differs": BigInteger(Int8),
    UpdateExists => "confl_update_exists": BigInteger(Int8),
    UpdateMissing => "confl_update_missing": BigInteger(Int8),
    DeleteOriginDiffers => "confl_delete_origin_differs": BigInteger(Int8),
    DeleteMissing => "confl_delete_missing": BigInteger(Int8),
    MultipleUniqueConflicts => "confl_multiple_unique_conflicts": BigInteger(Int8),
    Reset => "stats_reset": TimestampTz(TimestampTz),
], [ApplyError, SyncError, InsertExists, UpdateOriginDiffers, UpdateExists, UpdateMissing, DeleteOriginDiffers, DeleteMissing, MultipleUniqueConflicts, Reset]);
