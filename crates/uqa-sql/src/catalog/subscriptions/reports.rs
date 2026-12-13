//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The worker function and view use different column orders. Both read
//! the same field definitions and the view adds the subscription name.

use crate::catalog::record_function::fields::report;

report!(WORKERS, WorkerField, 6118, "pg_stat_get_subscription", [WorkerField::Subscription.name() => Oid], [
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

report!(COUNTERS, CounterField, 6231, "pg_stat_get_subscription_stats", [CounterField::Subscription.name() => Oid], [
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
