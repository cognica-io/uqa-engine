//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL declarations for the WAL sender and receiver reports.

use super::{
    backend_activity::{Field as Activity, ViewColumn},
    record_function::fields::report,
};

report!(SENDERS,SenderField,3099,"pg_stat_get_wal_senders",[],[
    PID => "pid": Integer(Int4),
    State => "state": Text(Text),
    Sent => "sent_lsn": LogSequenceNumber(LogSequenceNumber),
    Write => "write_lsn": LogSequenceNumber(LogSequenceNumber),
    Flush => "flush_lsn": LogSequenceNumber(LogSequenceNumber),
    Replay => "replay_lsn": LogSequenceNumber(LogSequenceNumber),
    WriteLag => "write_lag": Interval(Interval),
    FlushLag => "flush_lag": Interval(Interval),
    ReplayLag => "replay_lag": Interval(Interval),
    Priority => "sync_priority": Integer(Int4),
    SyncState => "sync_state": Text(Text),
    ReplyTime => "reply_time": TimestampTz(TimestampTz),
]);

/// The view joins the live WAL sender to the activity snapshot by PID.
pub const SENDER_ACTIVITY: &[ViewColumn] = &[
    ViewColumn::Output(Activity::UserOID),
    ViewColumn::UserName,
    ViewColumn::Output(Activity::ApplicationName),
    ViewColumn::Output(Activity::ClientAddress),
    ViewColumn::Output(Activity::ClientHostname),
    ViewColumn::Output(Activity::ClientPort),
    ViewColumn::Output(Activity::BackendStart),
    ViewColumn::Output(Activity::BackendXmin),
];

report!(RECEIVER,ReceiverField,3317,"pg_stat_get_wal_receiver",[],[
    PID => "pid": Integer(Int4),
    Status => "status": Text(Text),
    Start => "receive_start_lsn": LogSequenceNumber(LogSequenceNumber),
    StartTimeline => "receive_start_tli": Integer(Int4),
    Written => "written_lsn": LogSequenceNumber(LogSequenceNumber),
    Flushed => "flushed_lsn": LogSequenceNumber(LogSequenceNumber),
    Timeline => "received_tli": Integer(Int4),
    LastSent => "last_msg_send_time": TimestampTz(TimestampTz),
    LastReceived => "last_msg_receipt_time": TimestampTz(TimestampTz),
    LatestEnd => "latest_end_lsn": LogSequenceNumber(LogSequenceNumber),
    LatestEndTime => "latest_end_time": TimestampTz(TimestampTz),
    Slot => "slot_name": Text(Text),
    Host => "sender_host": Text(Text),
    Port => "sender_port": Integer(Int4),
    ConnectionInfo => "conninfo": Text(Text),
]);
