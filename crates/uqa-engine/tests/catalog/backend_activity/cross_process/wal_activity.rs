//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{next_command, open_database, Client, Engine, Path, Value};
use std::num::NonZeroU32;
use uqa_core::LogSequenceNumber;
use uqa_engine::{
    ClientConnection, WALReceiverProgress, WALReceiverSource, WALReceiverState, WALSenderProgress,
    WALSenderState,
};
use uqa_storage::encryption_key::AuxiliaryFile;

fn source() -> WALReceiverSource {
    WALReceiverSource {
        host: "primary".into(),
        port: 5432,
        slot: None,
        start: LogSequenceNumber(42),
        timeline: NonZeroU32::MIN,
    }
}

fn check_live(db: &Engine, sender: &str, receiver: &str) {
    for (sql, expected) in [
        ("SELECT state AS report FROM pg_stat_replication", sender),
        (
            "SELECT status AS report FROM pg_stat_wal_receiver",
            receiver,
        ),
    ] {
        let rows = db.sql(sql, &[]).unwrap().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["report"], Value::Str(expected.into()));
    }
    assert_eq!(
        db.start_wal_receiver(source()).err().unwrap().sqlstate(),
        Some("55006")
    );
    assert_eq!(
        db.start_wal_sender(ClientConnection::default(), Some("outgoing"))
            .err()
            .unwrap()
            .sqlstate(),
        Some("55006")
    );
}

const SLOT: &str =
    "SELECT inactive_since FROM pg_replication_slots WHERE slot_name='outgoing' AND NOT active";

fn inactive_since(db: &Engine) -> i64 {
    let rows = db.sql(SLOT, &[]).unwrap().rows;
    let Value::Temporal(uqa_core::TemporalValue::TimestampTz { postgres_micros }) =
        rows[0]["inactive_since"]
    else {
        panic!("missing release time");
    };
    postgres_micros + uqa_core::POSTGRES_EPOCH_MICROS
}

pub(super) fn observe(db: &Engine, path: &Path) {
    check_live(db, "startup", "starting");
    std::fs::write(path.with_extension("rejected"), []).unwrap();
    assert_eq!(next_command().as_deref(), Some("published"));
    check_live(db, "streaming", "streaming");
    std::fs::write(path.with_extension("published"), []).unwrap();
    assert_eq!(next_command().as_deref(), Some("retired"));
    let released = inactive_since(db);
    std::fs::write(path.with_extension("observed"), released.to_string()).unwrap();
    let sender = db
        .start_wal_sender(ClientConnection::default(), Some("outgoing"))
        .unwrap();
    let receiver = db.start_wal_receiver(source()).unwrap();
    drop((sender, receiver));
    std::fs::write(
        path.with_extension("latest"),
        inactive_since(db).to_string(),
    )
    .unwrap();
    std::fs::write(path.with_extension("retired"), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
fn failed_publication_preserves_last_report_and_exclusive_claims(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wal.db");
    let db = open_database(provider, &path, false);
    db.sql(
        "CREATE ROLE reporter LOGIN; SELECT pg_create_physical_replication_slot('outgoing',true)",
        &[],
    )
    .unwrap();
    let mut client = Client::start(provider, &path, false);
    client.wait_for(&path.with_extension("ready"));
    let registry =
        rusqlite::Connection::open(AuxiliaryFile::RelationIdentities.path(&path)).unwrap();
    let backend_count = || {
        registry
            .query_row("SELECT count(*) FROM lock_backends", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    let count = backend_count();
    registry.execute_batch("CREATE TRIGGER reject_registration BEFORE INSERT ON lock_backend_activity
        WHEN NOT EXISTS (SELECT 1 FROM lock_backend_activity WHERE backend_number=NEW.backend_number)
        BEGIN SELECT RAISE(ABORT, 'registration failed'); END;").unwrap();
    let error = db.start_wal_receiver(source()).err().unwrap();
    assert!(error.to_string().contains("registration failed"), "{error}");
    assert_eq!(backend_count(), count);
    registry
        .execute_batch("DROP TRIGGER reject_registration")
        .unwrap();
    assert!(db
        .sql("SELECT * FROM pg_stat_wal_receiver", &[])
        .unwrap()
        .rows
        .is_empty());
    let sender = db
        .start_wal_sender(ClientConnection::default(), Some("outgoing"))
        .unwrap();
    let receiver = db.start_wal_receiver(source()).unwrap();
    let outgoing = WALSenderProgress {
        state: WALSenderState::Streaming,
        ..Default::default()
    };
    let incoming = WALReceiverProgress {
        state: WALReceiverState::Streaming,
        ..Default::default()
    };
    registry
        .execute_batch(&format!(
            "CREATE TRIGGER reject_update BEFORE UPDATE OF command ON lock_backend_activity
        WHEN NEW.backend_number IN (SELECT backend_number FROM lock_backends WHERE pid IN ({},{}))
        BEGIN SELECT RAISE(ABORT, 'report failed'); END;",
            sender.pid(),
            receiver.pid()
        ))
        .unwrap();
    for error in [
        sender.progress(outgoing).unwrap_err(),
        receiver.progress(incoming).unwrap_err(),
    ] {
        assert!(error.to_string().contains("report failed"), "{error}");
    }
    check_live(&db, "startup", "starting");
    client.command("wal");
    client.wait_for(&path.with_extension("rejected"));
    registry
        .execute_batch("DROP TRIGGER reject_update")
        .unwrap();
    sender.progress(outgoing).unwrap();
    receiver.progress(incoming).unwrap();
    check_live(&db, "streaming", "streaming");
    client.command("published");
    client.wait_for(&path.with_extension("published"));
    registry
        .execute_batch(
            "CREATE TRIGGER reject_retirement BEFORE INSERT ON lock_slot_releases
        BEGIN SELECT RAISE(ABORT, 'release failed'); END;",
        )
        .unwrap();
    drop(receiver);
    let pid = sender.pid();
    let start = uqa_core::clock_timestamp_micros();
    drop(sender);
    let end = uqa_core::clock_timestamp_micros();
    let error = db.sql(SLOT, &[]).unwrap_err();
    assert!(error.to_string().contains("release failed"), "{error}");
    registry
        .execute_batch("DROP TRIGGER reject_retirement")
        .unwrap();
    // The timestamp can now be stored, but keep the old backend row
    // until a new sender in the peer has acquired and released this slot.
    registry
        .execute_batch(&format!(
            "CREATE TRIGGER reject_delete BEFORE DELETE ON lock_backends
        WHEN OLD.pid = {pid} BEGIN SELECT RAISE(ABORT, 'unregister failed'); END;"
        ))
        .unwrap();
    let error = db.sql(SLOT, &[]).unwrap_err();
    assert!(error.to_string().contains("unregister failed"), "{error}");
    client.command("retired");
    client.wait_for(&path.with_extension("retired"));
    client.finish(false);
    let observed = |name| {
        std::fs::read_to_string(path.with_extension(name))
            .unwrap()
            .parse::<i64>()
            .unwrap()
    };
    assert!((start..=end).contains(&observed("observed")));
    registry
        .execute_batch("DROP TRIGGER reject_delete")
        .unwrap();
    assert_eq!(inactive_since(&db), observed("latest"));
}
