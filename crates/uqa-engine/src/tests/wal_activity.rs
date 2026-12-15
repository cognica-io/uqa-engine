//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::Provider;
use crate::{
    ClientConnection, ClientPeer, Engine, WALReceiverProgress, WALReceiverSource, WALReceiverState,
    WALSenderProgress, WALSenderState, WALSyncState,
};
use std::{num::NonZeroU32, time::Duration};
use uqa_core::{replication_slot::SlotName, LogSequenceNumber, TemporalValue, Value};

const IDLE: &str = include_str!("../../../../tests/parity/pg18/wal_activity.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reports_follow_postgresql(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("reports"));
    super::pg18_oracle::verify(&db, IDLE);
}

pub(crate) fn source() -> WALReceiverSource {
    WALReceiverSource {
        start: LogSequenceNumber(0x1_0000_1234),
        timeline: NonZeroU32::new(2).unwrap(),
        host: "server's\\host".to_owned(),
        port: 5432,
        slot: Some(SlotName::parse("origin_slot").unwrap()),
    }
}

fn rows(db: &Engine, sql: &str) -> Vec<uqa_sql::ResultRow> {
    db.sql(sql, &[]).unwrap().rows
}

fn inactive_since(row: &uqa_sql::ResultRow) -> i64 {
    let Value::Temporal(TemporalValue::TimestampTz { postgres_micros }) = row["inactive_since"]
    else {
        panic!("missing slot inactivity timestamp");
    };
    postgres_micros + uqa_core::POSTGRES_EPOCH_MICROS
}

const SENDERS: &str = "SELECT * FROM pg_stat_replication";
const RAW: &str = "SELECT * FROM pg_stat_get_wal_senders()";
const RECEIVER: &str = "SELECT * FROM pg_stat_wal_receiver";

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn live_senders_join_the_observers_snapshot_by_pid(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("snapshot"));
    let peer = (!matches!(provider, Provider::Memory)).then(|| db.new_session().unwrap());
    let worker = peer.as_ref().unwrap_or(&db);
    worker.sql("SELECT pg_create_physical_replication_slot('wal_stream',true); SET application_name='follower'",&[]).unwrap();
    db.sql("BEGIN", &[]).unwrap();
    assert!(rows(&db, SENDERS).is_empty());
    let claim = || worker.start_wal_sender(ClientConnection::default(), Some("wal_stream"));
    let sender = claim().unwrap();
    let pid = Value::Int(sender.pid().into());

    let active = "SELECT active_pid,inactive_since,restart_lsn FROM pg_replication_slots WHERE slot_name='wal_stream'";
    let held = rows(&db, active);
    assert_eq!(held[0]["active_pid"], pid);
    assert_eq!(held[0]["inactive_since"], Value::Null);
    let drop_slot = "SELECT pg_drop_replication_slot('wal_stream')";
    assert_eq!(rows(&db, RAW)[0]["pid"], pid);
    assert!(rows(&db, SENDERS).is_empty());
    db.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    let started = rows(&db, SENDERS);
    assert_eq!(started[0]["pid"], pid);
    assert_eq!(
        started[0]["application_name"],
        Value::Str("follower".into())
    );
    assert_eq!(started[0]["state"], Value::Str("startup".into()));
    assert_eq!(started[0]["sync_state"], Value::Str("async".into()));
    let lsn = LogSequenceNumber(0x2_0000_0031);
    sender
        .progress(WALSenderProgress {
            state: WALSenderState::Streaming,
            sent: Some(lsn),
            written: Some(LogSequenceNumber(lsn.0 - 2)),
            flushed: Some(LogSequenceNumber(lsn.0 - 3)),
            replayed: Some(LogSequenceNumber(lsn.0 - 7)),
            flush_lag: Some(Duration::from_micros(173)),
            sync: WALSyncState::Synchronous(NonZeroU32::new(3).unwrap().try_into().unwrap()),
            reply_time: Some(1_700_000_000_000_000),
            ..Default::default()
        })
        .unwrap();
    let updated = rows(&db, SENDERS);
    let current = &updated[0];
    assert_eq!(current["sent_lsn"], Value::LogSequenceNumber(lsn));
    assert_eq!(current["write_lag"], Value::Null);
    assert_eq!(
        current["flush_lag"],
        Value::Temporal(TemporalValue::Interval {
            months: 0,
            days: 0,
            micros: 173
        })
    );
    assert_eq!(current["state"], Value::Str("streaming".into()));
    assert_eq!(current["sync_state"], Value::Str("sync".into()));
    assert_eq!(current["sync_priority"], Value::Int(3));
    let raw = rows(&db, RAW);
    for (name, value) in &raw[0] {
        assert_eq!(&current[name.as_str()], value, "{name}");
    }
    let release_start = uqa_core::clock_timestamp_micros();
    drop(sender);
    let released = uqa_core::clock_timestamp_micros();
    assert!(rows(&db, RAW).is_empty());
    assert!(rows(&db, SENDERS).is_empty());
    let activity = "SELECT pid FROM pg_stat_activity WHERE backend_type='walsender'";
    assert_eq!(rows(&db, activity)[0]["pid"], pid);
    db.sql("COMMIT", &[]).unwrap();
    assert!(rows(&db, activity).is_empty());
    let stopped = rows(&db, active);
    assert_eq!(stopped[0]["active_pid"], Value::Null);
    assert_eq!(stopped[0]["restart_lsn"], held[0]["restart_lsn"]);
    assert!((release_start..=released).contains(&inactive_since(&stopped[0])));
    assert_eq!(rows(worker, active), stopped);
    let claimed = claim().unwrap();
    assert_eq!(claim().err().unwrap().sqlstate(), Some("55006"));
    assert_eq!(
        worker.sql(drop_slot, &[]).unwrap_err().sqlstate(),
        Some("55006")
    );
    drop(claimed);
    worker.sql(drop_slot, &[]).unwrap();
    assert_eq!(claim().err().unwrap().sqlstate(), Some("42704"));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn slot_advance_and_replacement_supersede_sender_release(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("reuse"));
    let create = "SELECT pg_create_physical_replication_slot('wal_stream',true)";
    let active =
        "SELECT inactive_since,restart_lsn FROM pg_replication_slots WHERE slot_name='wal_stream'";
    let claim = || {
        db.start_wal_sender(ClientConnection::default(), Some("wal_stream"))
            .unwrap()
    };
    db.sql(create, &[]).unwrap();
    let held = rows(&db, active);
    drop(claim());
    let before_advance = uqa_core::clock_timestamp_micros();
    db.sql(
        "SELECT pg_replication_slot_advance('wal_stream','FFFFFFFF/FFFFFFFF')",
        &[],
    )
    .unwrap();
    let advanced = rows(&db, active);
    assert_eq!(advanced[0]["restart_lsn"], held[0]["restart_lsn"]);
    assert!(inactive_since(&advanced[0]) >= before_advance);
    drop(claim());
    db.sql("SELECT pg_drop_replication_slot('wal_stream')", &[])
        .unwrap();
    let reusing = uqa_core::clock_timestamp_micros();
    db.sql(create, &[]).unwrap();
    let created = rows(&db, active);
    assert!(inactive_since(&created[0]) >= reusing);
    assert_ne!(created[0]["restart_lsn"], held[0]["restart_lsn"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn receiver_lifetime_and_replication_privileges(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("visibility"));
    db.sql(
        "CREATE ROLE observer LOGIN; CREATE ROLE streamer LOGIN REPLICATION",
        &[],
    )
    .unwrap();
    db.sql("SET ROLE observer", &[]).unwrap();
    let observer = &db;
    assert_eq!(
        observer
            .start_wal_receiver(source())
            .err()
            .unwrap()
            .sqlstate(),
        Some("42501")
    );
    assert_eq!(
        observer
            .start_wal_sender(ClientConnection::default(), None)
            .err()
            .unwrap()
            .sqlstate(),
        Some("42501")
    );
    db.sql("RESET ROLE", &[]).unwrap();
    let publisher = (!matches!(provider, Provider::Memory))
        .then(|| db.new_session_for_user("streamer").unwrap());
    let owner = publisher.as_ref().unwrap_or(&db);
    let user = rows(owner, "SELECT current_user AS login_name")[0]["login_name"].clone();
    let sender = owner
        .start_wal_sender(
            ClientConnection {
                peer: ClientPeer::TCP {
                    peer: "127.0.0.1:37659".parse().unwrap(),
                    hostname: None,
                },
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let receiver = db.start_wal_receiver(source()).unwrap();
    assert_eq!(
        db.start_wal_receiver(source()).err().unwrap().sqlstate(),
        Some("55006")
    );
    receiver
        .progress(WALReceiverProgress {
            state: WALReceiverState::Streaming,
            written: Some(LogSequenceNumber(0x2_0000_0010)),
            flushed: Some(LogSequenceNumber(0x2_0000_0004)),
            timeline: Some(NonZeroU32::new(4).unwrap()),
            latest_end: Some(LogSequenceNumber(0x2_0000_0020)),
            ..Default::default()
        })
        .unwrap();
    db.sql("SET ROLE observer", &[]).unwrap();
    for (reader, port) in std::iter::once((observer, Value::Null)).chain(
        publisher
            .iter()
            .map(|streamer| (streamer, Value::Int(37659))),
    ) {
        let status = rows(reader, SENDERS);
        assert_eq!(status[0]["pid"], Value::Int(sender.pid().into()));
        assert_eq!(status[0]["usename"], user);
        assert_eq!(status[0]["client_port"], port);
        assert_eq!(status[0]["state"], Value::Null);
        assert_eq!(rows(reader, RAW)[0]["state"], Value::Null);
        let recv = rows(reader, RECEIVER);
        assert_eq!(recv[0]["pid"], Value::Int(receiver.pid().into()));
        assert_eq!(recv[0]["status"], Value::Null);
        assert_eq!(recv[0]["conninfo"], Value::Null);
    }
    db.sql("RESET ROLE; GRANT pg_read_all_stats TO observer", &[])
        .unwrap();
    let privileged = rows(&db, SENDERS);
    db.sql("SET ROLE observer", &[]).unwrap();
    assert_eq!(rows(observer, SENDERS), privileged);
    let recv = rows(observer, RECEIVER);
    db.sql("RESET ROLE", &[]).unwrap();
    assert_eq!(recv, rows(&db, "SELECT * FROM pg_stat_get_wal_receiver()"));
    assert_eq!(recv[0]["status"], Value::Str("streaming".into()));
    assert_eq!(
        recv[0]["receive_start_lsn"],
        Value::LogSequenceNumber(source().start)
    );
    assert_eq!(recv[0]["received_tli"], Value::Int(4));
    assert_eq!(recv[0]["slot_name"], Value::Str("origin_slot".into()));
    assert_eq!(recv[0]["sender_host"], Value::Str(source().host));
    assert_eq!(
        recv[0]["conninfo"],
        Value::Str(r"host='server\'s\\host' port=5432".into())
    );
    drop(receiver);
    assert!(rows(observer, RECEIVER).is_empty());
    assert!(db.start_wal_receiver(source()).is_ok());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn only_the_current_sender_can_report_claimed_slot_usage(#[case] provider: Provider) {
    use crate::ReplicationSlotActivity;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("active_slot"));
    db.sql(
        "SELECT pg_create_logical_replication_slot('decoder','pgoutput');
            SELECT pg_create_physical_replication_slot('standby',true)",
        &[],
    )
    .unwrap();
    let event = ReplicationSlotActivity::Transaction { bytes: 93 };
    for name in [None, Some("standby")] {
        let sender = db
            .start_wal_sender(ClientConnection::default(), name)
            .unwrap();
        assert_eq!(
            sender.report_decoding(event).unwrap_err().sqlstate(),
            Some("55000")
        );
    }
    let sender = db
        .start_wal_sender(ClientConnection::default(), Some("decoder"))
        .unwrap();
    sender.report_decoding(event).unwrap();
    assert_eq!(
        db.report_replication_slot_activity("decoder", event)
            .unwrap_err()
            .sqlstate(),
        Some("55006")
    );
    let totals = || {
        rows(
            &db,
            "SELECT total_bytes FROM pg_stat_replication_slots WHERE slot_name='decoder'",
        )[0]["total_bytes"]
            .clone()
    };
    assert_eq!(totals(), Value::Int(93));
    db.sql("SELECT pg_stat_reset_replication_slot('decoder')", &[])
        .unwrap();
    assert_eq!(totals(), Value::Int(0));
    sender.report_decoding(event).unwrap();
    drop(sender);
    db.report_replication_slot_activity("decoder", event)
        .unwrap();
    assert_eq!(totals(), Value::Int(186));
}

#[test]
fn timeline_bits_and_sync_priority_fit_the_wire_columns() {
    use crate::WALSyncPriority;
    use uqa_sql::catalog::wal_activity::{ReceiverField, SenderField};

    let positive = i32::MAX.cast_unsigned();
    let priority = WALSyncPriority::try_from(NonZeroU32::new(positive).unwrap()).unwrap();
    assert_eq!(priority.get(), i32::MAX);
    for invalid in [positive + 1, u32::MAX] {
        assert!(WALSyncPriority::try_from(NonZeroU32::new(invalid).unwrap()).is_err());
        assert!(serde_json::from_value::<WALSyncPriority>(invalid.into()).is_err());
    }
    let directory = tempfile::tempdir().unwrap();
    let db = Provider::Memory.open(&directory.path().join("int4"));
    let sender = db
        .start_wal_sender(ClientConnection::default(), None)
        .unwrap();
    sender
        .progress(WALSenderProgress {
            sync: WALSyncState::Potential(priority),
            ..Default::default()
        })
        .unwrap();
    let receiver = db
        .start_wal_receiver(WALReceiverSource {
            timeline: NonZeroU32::new(positive + 1).unwrap(),
            ..source()
        })
        .unwrap();
    receiver
        .progress(WALReceiverProgress {
            timeline: Some(NonZeroU32::MAX),
            ..Default::default()
        })
        .unwrap();
    let senders = rows(&db, SENDERS);
    let receivers = rows(&db, RECEIVER);
    assert_eq!(
        receivers,
        rows(&db, "SELECT * FROM pg_stat_get_wal_receiver()")
    );
    for (value, ty, expected) in [
        (
            &senders[0]["sync_priority"],
            SenderField::Priority.column_type(),
            i32::MAX,
        ),
        (
            &receivers[0]["receive_start_tli"],
            ReceiverField::StartTimeline.column_type(),
            i32::MIN,
        ),
        (
            &receivers[0]["received_tli"],
            ReceiverField::Timeline.column_type(),
            -1,
        ),
    ] {
        assert_eq!(value, &Value::Int(expected.into()));
        let encoded = uqa_sql::result::format_postgres_binary_with_catalog_and_control(
            value,
            &ty,
            None,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .unwrap();
        assert_eq!(encoded.as_slice(), expected.to_be_bytes());
    }
}
