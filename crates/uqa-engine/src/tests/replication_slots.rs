//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::Provider;
use crate::ReplicationSlotActivity;
use uqa_core::Value;

const CATALOG: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_catalog.expected.json");
const LIFECYCLE: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_lifecycle.expected.json");
const ROLES: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_roles.expected.json");
const OPERATIONS: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_operations.expected.json");
const ERRORS: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_errors.expected.json");
const CAPACITY: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_capacity.expected.json");
const BINDING: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_binding.expected.json");
const CAUGHT_ERROR: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_caught_error.expected.json");
const SCALAR_BINDING: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_scalar_binding.expected.json");
const COPY: &str =
    include_str!("../../../../tests/parity/pg18/replication_slot_copy.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn slots_follow_postgresql(
    #[case] provider: Provider,
    #[values(
        CATALOG,
        LIFECYCLE,
        ROLES,
        OPERATIONS,
        ERRORS,
        CAPACITY,
        BINDING,
        SCALAR_BINDING,
        CAUGHT_ERROR,
        COPY
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("slots"));
    super::pg18_oracle::verify(&db, transcript);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn temporary_slots_belong_to_the_creating_backend(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("lease"));
    let peer = (!matches!(provider, Provider::Memory)).then(|| db.new_session().unwrap());
    let owner = peer.as_ref().unwrap_or(&db);
    owner.sql("BEGIN; SAVEPOINT saved; SELECT pg_create_physical_replication_slot('worker',true,true); ROLLBACK TO saved; ROLLBACK",&[]).unwrap();
    if peer.is_none() {
        let owned="SELECT slot_name FROM pg_replication_slots WHERE active AND temporary AND active_pid=pg_backend_pid()";
        assert_eq!(db.sql(owned, &[]).unwrap().rows.len(), 1);
        assert_eq!(
            db.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
            Some("22012")
        );
        assert!(db.sql(owned, &[]).unwrap().rows.is_empty());
        return;
    }
    let visible = || {
        db.sql("SELECT slot_name FROM pg_replication_slots WHERE active AND temporary AND active_pid<>pg_backend_pid()",&[]).unwrap().rows
    };
    assert_eq!(visible().len(), 1);
    for query in [
        "SELECT pg_drop_replication_slot('worker')",
        "SELECT pg_replication_slot_advance('worker','FFFFFFFF/FFFFFFFF')",
    ] {
        assert_eq!(db.sql(query, &[]).unwrap_err().sqlstate(), Some("55006"));
    }
    assert_eq!(visible().len(), 1);
    drop(peer);
    assert!(visible().is_empty());
    db.sql("SELECT pg_create_physical_replication_slot('worker')", &[])
        .unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn decoding_usage_follows_creation_and_fetch_consistency(#[case] provider: Provider) {
    use ReplicationSlotActivity as Event;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("usage"));
    let peer = (!matches!(provider, Provider::Memory)).then(|| db.new_session().unwrap());
    let worker = peer.as_ref().unwrap_or(&db);
    let create = "SELECT pg_create_logical_replication_slot('feed','pgoutput')";
    db.sql(create, &[]).unwrap();
    let read = || {
        db.sql(
            "SELECT * FROM pg_stat_replication_slots WHERE slot_name='feed'",
            &[],
        )
        .unwrap()
        .rows
        .remove(0)
    };
    let initial = read();
    db.sql("SET stats_fetch_consistency='snapshot'; BEGIN", &[])
        .unwrap();
    assert_eq!(initial, read());
    for event in [
        Event::Spill {
            bytes: 16,
            first_in_transaction: true,
        },
        Event::Spill {
            bytes: 8,
            first_in_transaction: false,
        },
        Event::Stream {
            bytes: 12,
            first_in_transaction: true,
        },
        Event::Transaction { bytes: 38 },
    ] {
        worker
            .report_replication_slot_activity("feed", event)
            .unwrap();
    }
    assert_eq!(initial, read());
    db.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    let current = read();
    for (column, count) in [
        ("spill_txns", 1),
        ("spill_count", 2),
        ("spill_bytes", 24),
        ("stream_txns", 1),
        ("stream_count", 1),
        ("stream_bytes", 12),
        ("total_txns", 1),
        ("total_bytes", 38),
    ] {
        assert_eq!(current[column], Value::Int(count));
    }
    db.sql("COMMIT; SELECT pg_stat_reset_replication_slot('feed')", &[])
        .unwrap();
    let reset = read();
    assert_eq!(reset["total_txns"], Value::Int(0));
    assert_ne!(reset["stats_reset"], Value::Null);
    db.sql("SELECT pg_drop_replication_slot('feed')", &[])
        .unwrap();
    db.sql(create, &[]).unwrap();
    assert_eq!(initial, read());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn outer_command_errors_retire_temporary_slots(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("protocol"));
    let statement = db.prepare_statement("SELECT 1 / $1::int", &[]).unwrap();
    let create = || {
        db.sql(
            "SELECT pg_create_physical_replication_slot('bindslot',false,true)",
            &[],
        )
        .unwrap();
    };
    let check = |error: uqa_sql::SQLError, state: &str| {
        assert_eq!(error.sqlstate(), Some(state), "{error}");
        let remaining = db
            .sql(
                "SELECT slot_name FROM pg_replication_slots WHERE slot_name='bindslot'",
                &[],
            )
            .unwrap();
        assert!(
            remaining.rows.is_empty(),
            "temporary slot survived SQLSTATE {state}"
        );
    };
    create();
    check(
        db.execute_prepared_statement(&statement, &[]).unwrap_err(),
        "08P01",
    );
    create();
    check(
        db.execute_prepared_statement(&statement, &[uqa_sql::SQLParam::Scalar(Value::Int(0))])
            .unwrap_err(),
        "22012",
    );
    db.finalize_prepared_statement(&statement);
    create();
    check(
        db.execute_prepared_statement(&statement, &[]).unwrap_err(),
        "26000",
    );
    create();
    check(
        db.describe_prepared_statement(&statement).err().unwrap(),
        "26000",
    );
    create();
    check(
        db.sql_simple_query("SELECT 1; SELECT 1/0", &[], |_| Ok(()))
            .unwrap_err(),
        "22012",
    );
    create();
    check(db.sql_cursor("SELECT 1/0", &[]).err().unwrap(), "22012");
    create();
    check(
        db.copy_from("COPY absent_table FROM STDIN", std::io::empty())
            .unwrap_err(),
        "42P01",
    );
}
