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

    let active = "SELECT active_pid FROM pg_replication_slots WHERE slot_name='wal_stream'";
    assert_eq!(rows(&db, active)[0]["active_pid"], pid);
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
    sender.progress(WALSenderProgress {
        state: WALSenderState::Streaming,
        sent: Some(lsn),
        written: Some(LogSequenceNumber(lsn.0 - 2)),
        flushed: Some(LogSequenceNumber(lsn.0 - 3)),
        replayed: Some(LogSequenceNumber(lsn.0 - 7)),
        flush_lag: Some(Duration::from_micros(173)),
        sync: WALSyncState::Synchronous(NonZeroU32::new(3).unwrap()),
        reply_time: Some(1_700_000_000_000_000),
        ..Default::default()
    });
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
    drop(sender);
    assert!(rows(&db, RAW).is_empty());
    assert!(rows(&db, SENDERS).is_empty());
    let activity = "SELECT pid FROM pg_stat_activity WHERE backend_type='walsender'";
    assert_eq!(rows(&db, activity)[0]["pid"], pid);
    db.sql("COMMIT", &[]).unwrap();
    assert!(rows(&db, activity).is_empty());
    assert_eq!(rows(&db, active)[0]["active_pid"], Value::Null);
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
    receiver.progress(WALReceiverProgress {
        state: WALReceiverState::Streaming,
        written: Some(LogSequenceNumber(0x2_0000_0010)),
        flushed: Some(LogSequenceNumber(0x2_0000_0004)),
        timeline: Some(NonZeroU32::new(4).unwrap()),
        latest_end: Some(LogSequenceNumber(0x2_0000_0020)),
        ..Default::default()
    });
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
