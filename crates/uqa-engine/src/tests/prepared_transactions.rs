//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::Provider;
use crate::DatabaseStartup;

const CATALOG: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_catalog.expected.json");
const DISABLED: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_disabled.expected.json");
const IMPLICIT: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_implicit.expected.json");
const LIFECYCLE: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_lifecycle.expected.json");
const SEGMENTS: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_segments.expected.json");
const RESTRICTIONS: &str =
    include_str!("../../../../tests/parity/pg18/prepared_transactions_restrictions.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn disabled_two_phase_commit_matches_postgresql(
    #[case] provider: Provider,
    #[values(CATALOG, DISABLED, IMPLICIT)] transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("prepared"));
    super::pg18_oracle::verify(&db, transcript);
}

/// The reference servers in the configured comparisons have four slots.
pub(crate) fn configured() -> DatabaseStartup {
    DatabaseStartup::default()
        .with_max_prepared_transactions(4)
        .unwrap()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn configured_two_phase_commit_matches_postgresql(
    #[case] provider: Provider,
    #[values(LIFECYCLE, SEGMENTS, RESTRICTIONS)] transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    super::pg18_oracle::verify(&db, transcript);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_detached_transaction_retains_its_identity_until_the_second_phase(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("prepared");
    let open = || provider.open_with_startup(&path, configured());
    let rows = |db: &crate::Engine| {
        db.sql("SELECT * FROM pg_prepared_xacts ORDER BY gid", &[])
            .unwrap()
            .rows
    };
    let db = open();
    db.sql("CREATE TABLE prepared_rows(id integer PRIMARY KEY)", &[])
        .unwrap();
    let peer = db.new_session().unwrap();
    db.sql(
        "BEGIN; INSERT INTO prepared_rows VALUES (1); PREPARE TRANSACTION 'first'",
        &[],
    )
    .unwrap();
    db.sql(
        "BEGIN; INSERT INTO prepared_rows VALUES (2); PREPARE TRANSACTION 'second'",
        &[],
    )
    .unwrap();
    let pending = rows(&db);
    assert_eq!(pending.len(), 2);
    drop(db);
    assert_eq!(rows(&peer), pending);
    assert!(peer
        .sql("SELECT * FROM prepared_rows", &[])
        .unwrap()
        .rows
        .is_empty());
    drop(peer);

    let db = open();
    assert_eq!(rows(&db), pending);
    db.sql("ROLLBACK PREPARED 'second'", &[]).unwrap();
    db.sql("COMMIT PREPARED 'first'", &[]).unwrap();
    drop(db);
    let db = open();
    assert!(rows(&db).is_empty());
    let visible = db.sql("SELECT * FROM prepared_rows", &[]).unwrap().rows;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["id"], uqa_core::Value::Int(1));
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn detached_owner_blocks_until_resolution(
    #[case] provider: Provider,
    #[values(false, true)] already_waiting: bool,
    #[values(
        ("UPDATE pending SET v=2", "UPDATE pending SET v=3", "transactionid"),
        ("LOCK TABLE pending IN ACCESS EXCLUSIVE MODE", "SELECT * FROM pending", "relation")
    )]
    scenario: (&str, &'static str, &str),
) {
    use super::relation_lock_support::sql;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    let (action, blocked, kind) = scenario;
    sql(
        &db,
        "CREATE TABLE pending(v integer); INSERT INTO pending VALUES(1)",
    );
    let worker = db.new_session().unwrap();
    let pid = sql(&worker, "SELECT pg_backend_pid() AS pid").rows[0]["pid"].clone();
    let pid = uqa_sql::SQLParam::scalar(pid);
    sql(&worker, "SET lock_timeout='30s'");
    sql(&db, &format!("BEGIN; {action}"));
    let prepare = || sql(&db, "PREPARE TRANSACTION 'blocker'");
    if !already_waiting {
        prepare();
    }
    let task = thread::spawn(move || worker.sql(blocked, &[]));
    let observe = || {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let result = db.sql(
                "SELECT locktype,pg_blocking_pids(pid) AS blockers
             FROM pg_locks WHERE pid=$1::integer AND NOT granted",
                std::slice::from_ref(&pid),
            );
            if !result.as_ref().is_ok_and(|rows| rows.rows.is_empty())
                || task.is_finished()
                || Instant::now() >= deadline
            {
                break result;
            }
            thread::sleep(Duration::from_millis(1));
        }
    };
    if already_waiting {
        let rows = observe().unwrap().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let Value::Array(pids) = &rows[0]["blockers"] else {
            panic!("expected blocker array")
        };
        assert_eq!(
            pids.elements(),
            &[sql(&db, "SELECT pg_backend_pid() AS pid").rows[0]["pid"].clone()]
        );
        prepare();
    }
    let observed = observe();
    let release = db.sql("ROLLBACK PREPARED 'blocker'", &[]);
    let result = task.join().unwrap();
    release.unwrap();
    result.unwrap();
    let rows = observed.unwrap().rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["locktype"], Value::Str(kind.into()));
    let Value::Array(pids) = &rows[0]["blockers"] else {
        panic!("expected blocker array")
    };
    assert_eq!(pids.elements(), &[Value::Int(0)]);
}

/// The in-memory database has one SQL session. Its next transaction can
/// wait for its own former locks. Observe the wait from the lock manager.
#[rstest::rstest]
#[case::row("UPDATE pending SET v=2", "UPDATE pending SET v=3")]
#[case::relation("LOCK TABLE pending IN ACCESS EXCLUSIVE MODE", "SELECT * FROM pending")]
fn a_memory_transaction_can_wait_for_its_prepared_predecessor(
    #[case] action: &str,
    #[case] blocked: &'static str,
) {
    use super::relation_lock_support::sql;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let db = configured().in_memory().unwrap();
    sql(
        &db,
        "CREATE TABLE pending(v integer); INSERT INTO pending VALUES(1)",
    );
    let uqa_core::Value::Int(pid) = sql(&db, "SELECT pg_backend_pid() AS pid").rows[0]["pid"]
    else {
        panic!("missing session PID")
    };
    let pid = i32::try_from(pid).unwrap();
    sql(&db, "SET lock_timeout='30s'");
    sql(
        &db,
        &format!("BEGIN; {action}; PREPARE TRANSACTION 'blocker'"),
    );
    let locks = std::sync::Arc::clone(&db.row_locks);
    let cancel = db.runtime.cancellation.clone();
    let task = thread::spawn(move || {
        let result = db.sql(blocked, &[]);
        (db, result)
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let observed = loop {
        let owners = locks.blocking_pids(pid).unwrap();
        if !owners.is_empty() || task.is_finished() || Instant::now() >= deadline {
            break owners;
        }
        thread::sleep(Duration::from_millis(1));
    };
    cancel.cancel();
    let (db, result) = task.join().unwrap();
    assert_eq!(observed, [0]);
    assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
    assert!(locks.blocking_pids(pid).unwrap().is_empty());
    cancel.reset();
    sql(&db, "ROLLBACK PREPARED 'blocker'");
    sql(&db, blocked);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn table_creation_is_visible_only_after_commit_prepared(#[case] provider: Provider) {
    use super::relation_lock_support::sql;
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    sql(&db, "SET lock_timeout='2s'");

    sql(&db, "BEGIN");
    sql(
        &db,
        "CREATE TABLE created_prepared(id integer PRIMARY KEY, v integer)",
    );
    sql(&db, "INSERT INTO created_prepared VALUES (1,10)");
    sql(&db, "PREPARE TRANSACTION 'create_relation'");
    let state = db
        .sql(
            "SELECT to_regclass('created_prepared') IS NULL AS hidden",
            &[],
        )
        .unwrap();
    assert_eq!(state.rows[0]["hidden"], Value::Bool(true));
    sql(&db, "COMMIT PREPARED 'create_relation'");
    let rows = db.sql("SELECT * FROM created_prepared", &[]).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["v"], Value::Int(10));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn independent_prepared_updates_commit_in_reverse_order(#[case] provider: Provider) {
    use super::relation_lock_support::sql;
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    sql(&db, "SET lock_timeout='2s'");

    sql(
        &db,
        "CREATE TABLE detached_rows(id integer PRIMARY KEY, v integer) WITH (autovacuum_enabled = false)",
    );
    sql(&db, "INSERT INTO detached_rows VALUES (1,10),(2,20),(3,30)");
    sql(&db, "ANALYZE detached_rows");
    let changes = || {
        let state = db
            .measured_relation_size("public.detached_rows")
            .unwrap()
            .unwrap();
        serde_json::to_value(state).unwrap()["changes"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(changes(), 0);
    for (id, gid) in [(1, "left_owner"), (2, "right_owner")] {
        sql(&db, "BEGIN");
        sql(
            &db,
            &format!("UPDATE detached_rows SET v=v+{id} WHERE id={id}"),
        );
        sql(&db, &format!("PREPARE TRANSACTION '{gid}'"));
    }
    sql(&db, "UPDATE detached_rows SET v=v+3 WHERE id=3");
    let values = || {
        db.sql("SELECT v FROM detached_rows ORDER BY id", &[])
            .unwrap()
            .rows
            .into_iter()
            .map(|r| r["v"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(values(), [10, 20, 33].map(Value::Int));
    assert_eq!(changes(), 1);
    sql(&db, "COMMIT PREPARED 'right_owner'");
    assert_eq!(values(), [10, 22, 33].map(Value::Int));
    assert_eq!(changes(), 2);
    sql(&db, "COMMIT PREPARED 'left_owner'");
    assert_eq!(values(), [11, 22, 33].map(Value::Int));
    assert_eq!(changes(), 3);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_heap_replacements_keep_surviving_rows_and_the_declared_indexes(
    #[case] provider: Provider,
) {
    use super::relation_lock_support::sql;
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    sql(&db, "SET lock_timeout='2s'");
    sql(&db, "CREATE TABLE held_base(k integer PRIMARY KEY, v text)");
    sql(&db, "INSERT INTO held_base VALUES (1,'old')");
    sql(&db, "BEGIN");
    sql(&db, "ALTER TABLE held_base RENAME TO held_after");
    sql(&db, "PREPARE TRANSACTION 'held_alter'");
    sql(&db, "COMMIT PREPARED 'held_alter'");
    let first = sql(&db, "SELECT v FROM held_after").rows;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["v"], Value::Str("old".into()));
    sql(&db, "INSERT INTO held_after VALUES (2,'new')");
    sql(&db, "BEGIN");
    sql(&db, "CREATE INDEX held_after_v ON held_after(v)");
    sql(&db, "PREPARE TRANSACTION 'held_index'");
    sql(&db, "COMMIT PREPARED 'held_index'");
    let names = db.sql(
        "SELECT to_regclass('held_base') IS NULL AS gone, to_regclass('held_after_v') IS NOT NULL AS indexed",
        &[],
    )
    .unwrap().rows;
    assert_eq!(names[0]["gone"], Value::Bool(true));
    assert_eq!(names[0]["indexed"], Value::Bool(true));
    sql(&db, "BEGIN");
    sql(
        &db,
        "ALTER TABLE held_after ADD COLUMN stamp integer DEFAULT 18",
    );
    sql(&db, "PREPARE TRANSACTION 'held_col'");
    sql(&db, "COMMIT PREPARED 'held_col'");
    let rows = || {
        db.sql("SELECT k,v,stamp FROM held_after ORDER BY k", &[])
            .unwrap()
            .rows
    };
    let values = rows();
    assert_eq!(values.len(), 2, "{values:?}");
    assert_eq!(values[0]["stamp"], Value::Int(18));
    assert_eq!(values[0]["v"], Value::Str("old".into()));
    assert_eq!(values[1]["stamp"], Value::Int(18));
    sql(&db, "BEGIN");
    sql(&db, "TRUNCATE held_after");
    sql(&db, "PREPARE TRANSACTION 'held_trim'");
    sql(&db, "COMMIT PREPARED 'held_trim'");
    assert!(rows().is_empty());
    sql(&db, "INSERT INTO held_after VALUES (3,'last',4)");
    assert_eq!(rows()[0]["k"], Value::Int(3));
}

#[rstest::rstest]
#[case::enabled("")]
#[case::disabled(" WITH (autovacuum_enabled = false)")]
fn memory_analysis_and_a_detached_publication_share_the_pending_baseline(#[case] options: &str) {
    use super::relation_lock_support::sql;
    use uqa_core::Value;

    for outcome in ["ROLLBACK", "COMMIT"] {
        let db = configured().in_memory().unwrap();
        sql(&db, &format!("CREATE TABLE sampled(v integer){options}"));
        sql(&db, "INSERT INTO sampled VALUES (1), (2)");
        sql(&db, "ANALYZE sampled");
        sql(&db, "INSERT INTO sampled VALUES (3)");
        sql(&db, "BEGIN");
        sql(&db, "ANALYZE sampled");
        sql(&db, "PREPARE TRANSACTION 'sample'");
        let stats = db.column_stats("sampled").unwrap();
        assert_eq!(stats["v"].row_count, 3);
        assert_eq!(stats["v"].max_value, Some(Value::Int(3)));
        let maintenance = || {
            db.measured_relation_size("public.sampled")
                .unwrap()
                .unwrap()
        };
        let read = maintenance();
        assert!(!read.dirty());
        sql(&db, &format!("{outcome} PREPARED 'sample'"));
        let published = maintenance();
        assert!(!published.invalidates_existing_statistics());
        assert_eq!(published.same_analysis(&read), outcome == "ROLLBACK");
        assert_eq!(
            db.try_query_column_stats("public.sampled").unwrap()["v"].row_count,
            3
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_analysis_options_retain_committed_changes_and_distributions(
    #[case] provider: Provider,
) {
    use super::relation_lock_support::sql;
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    sql(
        &db,
        "CREATE TABLE sampled(v integer) WITH (autovacuum_enabled = false)",
    );
    sql(&db, "INSERT INTO sampled VALUES (1), (2)");
    sql(&db, "ANALYZE sampled");
    sql(&db, "INSERT INTO sampled VALUES (3)");
    let maintenance = || {
        db.measured_relation_size("public.sampled")
            .unwrap()
            .unwrap()
    };
    let original = maintenance();
    assert!(original.dirty());
    let check = || {
        assert_eq!(maintenance(), original);
        let stats = db.try_query_column_stats("public.sampled").unwrap();
        assert_eq!(stats["v"].max_value, Some(Value::Int(2)));
    };
    check();
    for outcome in ["ROLLBACK", "COMMIT"] {
        sql(&db, "BEGIN");
        sql(
            &db,
            "ALTER TABLE sampled SET (autovacuum_analyze_threshold = 7)",
        );
        sql(&db, "PREPARE TRANSACTION 'options'");
        sql(&db, &format!("{outcome} PREPARED 'options'"));
        check();
        let result = sql(
            &db,
            "SELECT reloptions::text AS options FROM pg_class WHERE oid = 'sampled'::regclass",
        );
        let Value::Str(options) = &result.rows[0]["options"] else {
            panic!("expected table options")
        };
        assert_eq!(
            options.contains("autovacuum_analyze_threshold=7"),
            outcome == "COMMIT"
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_writes_record_analysis_changes_only_on_commit(#[case] provider: Provider) {
    use super::relation_lock_support::sql;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("prepared"), configured());
    sql(
        &db,
        "CREATE TABLE sampled(v integer) WITH (autovacuum_enabled = false)",
    );
    sql(&db, "INSERT INTO sampled VALUES (1), (2)");
    sql(&db, "ANALYZE sampled");
    let maintenance = || {
        db.measured_relation_size("public.sampled")
            .unwrap()
            .unwrap()
    };
    let original = maintenance();
    assert!(!original.dirty());
    for outcome in ["ROLLBACK", "COMMIT"] {
        sql(&db, "BEGIN");
        sql(&db, "SAVEPOINT pending");
        sql(&db, "INSERT INTO sampled VALUES (4)");
        sql(&db, "ROLLBACK TO pending");
        sql(&db, "INSERT INTO sampled VALUES (3)");
        sql(&db, "UPDATE sampled SET v = v + 1 WHERE v = 3");
        sql(&db, "DELETE FROM sampled WHERE v = 1");
        sql(&db, "PREPARE TRANSACTION 'write'");
        sql(&db, &format!("{outcome} PREPARED 'write'"));
        if outcome == "ROLLBACK" {
            assert_eq!(maintenance(), original);
        } else {
            assert!(maintenance().dirty());
            assert_eq!(serde_json::to_value(maintenance()).unwrap()["changes"], 3);
        }
    }
}
