//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Statistics sampling and publication preserve concurrent writes and newer changes.

use super::*;
use std::sync::{atomic::Ordering, Arc};

fn sessions() -> (tempfile::TempDir, Engine, Engine) {
    sessions_for(0)
}

fn sessions_for(provider: usize) -> (tempfile::TempDir, Engine, Engine) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("statistics.db");
    let writer = match provider {
        0 => Engine::open(&path).unwrap(),
        1 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        2 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_redb::RedbStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!("unknown statistics provider"),
    };
    let worker = writer.new_session().unwrap();
    worker.drive_statistics_manually();
    writer.drive_statistics_manually();
    writer
        .sql(
            "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1)",
            &[],
        )
        .unwrap();
    (directory, writer, worker)
}

#[rstest::rstest]
fn a_statistics_receipt_covers_only_its_own_publication(#[values(0, 1, 2)] provider: usize) {
    use crate::open::PINNED_REVISION_SCANS;

    let (_directory, reader, worker) = sessions_for(provider);
    reader
        .sql(
            r#"CREATE TABLE "a.b" (n integer); INSERT INTO "a.b" VALUES (7)"#,
            &[],
        )
        .unwrap();
    let peer = reader.new_session().unwrap();
    peer.drive_statistics_manually();
    let untouched = reader.require_table("t").unwrap();
    assert!(worker.run_automatic_analyze(r#"public."a.b""#).unwrap());
    PINNED_REVISION_SCANS.set(0);
    let columns = [&reader, &peer].map(|session| {
        session.sql("SELECT 1", &[]).unwrap();
        session
            .require_table(r#""a.b""#)
            .unwrap()
            .column_stats
            .snapshot()
    });
    assert_eq!(PINNED_REVISION_SCANS.get(), 0);
    assert!(Arc::ptr_eq(&untouched, &reader.require_table("t").unwrap()));
    assert_eq!(columns[0]["n"].row_count, 1);
    assert!(uqa_core::memory::RetainedValue::ptr_eq(
        &columns[0],
        &columns[1]
    ));

    // The new sample cannot account for an intervening DDL commit.
    peer.sql(
        "CREATE TABLE added(n integer); INSERT INTO added VALUES (42)",
        &[],
    )
    .unwrap();
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(
        reader
            .sql("SELECT n FROM added", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&uqa_core::Value::Int(42))
    );
    assert_eq!(
        reader.require_table("t").unwrap().column_stats.read()["id"].row_count,
        1
    );

    // Nor may a matching receipt hide changes published after it.
    worker.sql("INSERT INTO t VALUES (2)", &[]).unwrap();
    assert_eq!(peer.sql("SELECT * FROM t", &[]).unwrap().rows.len(), 2);
}

#[rstest::rstest]
fn nested_statistics_cannot_certify_a_mixed_commit(#[values(0, 1, 2)] provider: usize) {
    let (_directory, reader, writer) = sessions_for(provider);
    reader.sql("CREATE TABLE other (id int)", &[]).unwrap();
    writer.begin().unwrap();
    assert!(writer.run_automatic_analyze("public.t").unwrap());
    writer.sql("INSERT INTO other VALUES (9)", &[]).unwrap();
    writer.commit().unwrap();
    assert!(reader.statistics.publication.lock().is_none());
    assert_eq!(
        reader
            .sql("SELECT id FROM other", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&uqa_core::Value::Int(9))
    );
    assert_eq!(
        reader.require_table("t").unwrap().column_stats.read()["id"].row_count,
        1
    );
}

#[test]
fn automatic_statistics_yield_to_a_serialized_writer_before_ddl_upgrade() {
    use std::sync::Arc;
    use uqa_storage_sqlite::{Catalog, ManagedConnection, SQLiteStorageBackend};

    let directory = tempfile::tempdir().unwrap();
    let connection = ManagedConnection::open(&directory.path().join("serialized.db")).unwrap();
    let writer = Engine::from_persistent_backends(
        Arc::new(Catalog::open(connection.clone()).unwrap()),
        Arc::new(SQLiteStorageBackend::new(connection)),
    )
    .unwrap();
    writer.drive_statistics_manually();
    let worker = writer.new_session().unwrap();
    worker.drive_statistics_manually();
    writer
        .sql(
            "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1)",
            &[],
        )
        .unwrap();
    assert!(!writer.versioned_backend_transactions());
    assert!(!worker.versioned_backend_transactions());
    writer.sql("BEGIN; INSERT INTO t VALUES (2)", &[]).unwrap();
    let cancellation = worker.cancellation_token();
    let (finished, completion) = std::sync::mpsc::sync_channel(1);
    let task = std::thread::spawn(move || {
        let result = worker.run_automatic_analyze("public.t");
        finished.send(()).unwrap();
        (worker, result)
    });
    let completed = completion
        .recv_timeout(std::time::Duration::from_secs(30))
        .is_ok();
    if !completed {
        cancellation.cancel();
        writer.sql("ROLLBACK", &[]).unwrap();
    }
    let (worker, result) = task.join().unwrap();
    assert!(
        completed,
        "automatic statistics waited behind the application's serialized writer"
    );
    assert!(
        !result.unwrap(),
        "contended automatic statistics must remain pending"
    );
    writer
        .sql("CREATE INDEX t_id_idx ON t (id); COMMIT", &[])
        .unwrap();
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 2);
}

#[rstest::rstest]
fn sampling_publishes_while_concurrent_writes_remain_pending(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    assert_eq!(sampled.row_count, 1);
    // Must complete while the maintenance reader is pinned; sampling cannot
    // reserve the backend writer or the application's statement gate.
    writer.sql("INSERT INTO t VALUES (2)", &[]).unwrap();
    backend.rollback_transaction().unwrap();
    assert!(worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    let catalog = worker.storage.catalog.as_ref().unwrap();
    assert_eq!(
        catalog.load_column_stats("public.t").unwrap()[0].row_count,
        1
    );
    assert!(MaintenanceState::load(catalog.as_ref(), "public.t")
        .unwrap()
        .dirty());
    assert!(!worker.run_automatic_analyze("public.t").unwrap());
    assert_analysis_counters(&writer, 0, 1);
    // The first explicit request refreshes the dirty sample through ANALYZE. The next request reuses it.
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 2);
    assert_analysis_counters(&writer, 1, 1);
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 2);
    assert_analysis_counters(&writer, 1, 1);
}

fn committed_changes(engine: &Engine, name: &str) -> Option<u64> {
    let json = engine
        .storage
        .catalog
        .as_deref()
        .unwrap()
        .get_metadata(&MaintenanceState::key(name))
        .unwrap()?;
    Some(
        serde_json::from_str::<serde_json::Value>(&json).unwrap()["changes"]
            .as_u64()
            .unwrap(),
    )
}

#[rstest::rstest]
fn automatic_analysis_counts_row_writes_across_definition_changes(
    #[values(0, 1, 2)] provider: usize,
) {
    let (_directory, writer, worker) = sessions_for(provider);
    writer
        .sql("INSERT INTO t SELECT g FROM generate_series(2,10) g", &[])
        .unwrap();
    writer
        .sql("ANALYZE t; UPDATE t SET id=-id WHERE id<=4", &[])
        .unwrap();
    assert_eq!(committed_changes(&writer, "public.t"), Some(4));
    writer
        .sql(
            "ALTER TABLE t ALTER COLUMN id SET DEFAULT 0;
                ALTER TABLE t ALTER COLUMN id SET STATISTICS 7;
                ALTER TABLE t RENAME COLUMN id TO n;
                ALTER TABLE t ADD CONSTRAINT nonzero CHECK(n<>0)",
            &[],
        )
        .unwrap();
    assert_eq!(committed_changes(&writer, "public.t"), Some(4));
    writer
        .sql(
            "BEGIN; UPDATE t SET n=11 WHERE n=5;
                SAVEPOINT before_move; ALTER TABLE t RENAME TO discarded;
                INSERT INTO discarded VALUES(12); ROLLBACK TO before_move;
                ALTER TABLE t RENAME TO moved;
                INSERT INTO moved VALUES (13); COMMIT",
            &[],
        )
        .unwrap();
    assert_eq!(committed_changes(&writer, "public.discarded"), None);
    assert_eq!(committed_changes(&writer, "public.t"), None);
    assert_eq!(committed_changes(&writer, "public.moved"), Some(6));
    assert!(!worker.run_automatic_analyze("public.moved").unwrap());
    writer
        .sql("CREATE TABLE t(id int); INSERT INTO t VALUES(1)", &[])
        .unwrap();
    assert_eq!(committed_changes(&writer, "public.t"), Some(1));
    writer.sql("DROP TABLE moved", &[]).unwrap();
    assert_eq!(committed_changes(&writer, "public.moved"), None);
}

#[rstest::rstest]
fn sampled_statistics_preserve_concurrent_committed_changes(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    let changes = |engine: &Engine| committed_changes(engine, "public.t").unwrap();
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    // Sixty changes make an analysis of one row due, and their statement records them.
    writer
        .sql(
            "INSERT INTO t SELECT n FROM generate_series(2, 61) AS g(n)",
            &[],
        )
        .unwrap();
    assert_eq!(changes(&writer), 60);
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    assert_eq!(sampled.row_count, 61);
    // A write after sampling contributes to the next analysis.
    writer.sql("INSERT INTO t VALUES (62)", &[]).unwrap();
    backend.rollback_transaction().unwrap();
    assert_eq!(changes(&writer), 61);
    assert!(worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    assert_eq!(changes(&writer), 1);
    assert!(!worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 62);
    assert_eq!(changes(&writer), 0);
    // The last analysis includes all preceding writes.
    writer.sql("INSERT INTO t VALUES (63)", &[]).unwrap();
    assert_eq!(changes(&writer), 1);

    // A concurrent commit survives publication of the earlier sample.
    worker.sql("BEGIN; ANALYZE t", &[]).unwrap();
    writer.sql("INSERT INTO t VALUES (64)", &[]).unwrap();
    assert_eq!(changes(&writer), 2);
    worker.sql("COMMIT", &[]).unwrap();
    assert_eq!(changes(&writer), 1);
    writer.sql("INSERT INTO t VALUES (65)", &[]).unwrap();
    assert_eq!(changes(&writer), 2);
    writer
        .sql(
            "INSERT INTO t SELECT n FROM generate_series(66, 120) AS g(n)",
            &[],
        )
        .unwrap();
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 120);
    assert_eq!(changes(&writer), 0);
}

#[test]
fn compressed_statistics_publication_can_finish_during_an_uncommitted_row_write() {
    let directory = tempfile::tempdir().unwrap();
    let writer = Engine::open_compressed(
        &directory.path().join("statistics.db"),
        uqa_storage_sqlite::SQLiteCompressionOptions::default(),
    )
    .unwrap();
    let worker = writer.new_session().unwrap();
    for engine in [&writer, &worker] {
        engine.drive_statistics_manually();
    }
    writer
        .sql(
            "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1)",
            &[],
        )
        .unwrap();
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    backend.rollback_transaction().unwrap();
    writer.sql("BEGIN; INSERT INTO t VALUES (2)", &[]).unwrap();

    let (finished, receive) = std::sync::mpsc::sync_channel(1);
    let waiting_thread = std::thread::spawn(move || {
        let result = worker.publish_automatic_analysis("public.t", sampled);
        finished.send(()).unwrap();
        (worker, result)
    });
    let progress = receive.recv_timeout(std::time::Duration::from_secs(30));
    if progress.is_err() {
        writer.sql("ROLLBACK", &[]).unwrap();
    }
    let (worker, published) = waiting_thread.join().unwrap();
    progress.expect("statistics publication waited for an unrelated private row write");
    assert!(published.unwrap());
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 1);
    // The later DML commit must dirty the published statistics rather than overwrite its maintenance state with an earlier snapshot.
    writer.sql("COMMIT", &[]).unwrap();
    assert!(
        MaintenanceState::load(worker.storage.catalog.as_deref().unwrap(), "public.t")
            .unwrap()
            .invalidates_existing_statistics()
    );
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 2);
}

#[test]
fn statistics_publication_waits_for_table_retirement_and_rechecks_its_identity() {
    for commit in [false, true] {
        let (_directory, writer, worker) = sessions();
        let backend = worker.storage.backend.as_ref().unwrap();
        backend.begin_read_transaction().unwrap();
        worker.refresh_pinned_transaction_snapshot().unwrap();
        let sampled = worker
            .collect_automatic_analysis("public.t")
            .unwrap()
            .unwrap();
        backend.rollback_transaction().unwrap();
        let relation = writer.sql_relation_lock_key("public.t").unwrap();
        writer.sql("BEGIN; DROP TABLE t", &[]).unwrap();
        let worker_id = worker.session_id;
        let publish =
            std::thread::spawn(move || worker.publish_automatic_analysis("public.t", sampled));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !writer.row_locks.waiting_for_relation(worker_id, relation)
            && !publish.is_finished()
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        let waited = writer.row_locks.waiting_for_relation(worker_id, relation);
        let completion = writer.sql(if commit { "COMMIT" } else { "ROLLBACK" }, &[]);
        let published = publish.join().unwrap();
        assert!(waited, "publication did not protect the table's lifetime");
        completion.unwrap();
        assert_eq!(published.unwrap(), !commit);
    }
}

#[rstest::rstest]
fn sampling_cannot_publish_into_a_same_name_replacement(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    backend.rollback_transaction().unwrap();
    writer.sql("DROP TABLE t; CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (3), (4), (5)", &[]).unwrap();
    assert!(!worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(worker.column_stats("t").unwrap()["id"].row_count, 3);
}

#[rstest::rstest]
fn automatic_samples_follow_statistics_object_identity(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    writer
        .sql(
            "CREATE STATISTICS retained ON (id+1) FROM t;
         CREATE STATISTICS replaced ON (id+2) FROM t",
            &[],
        )
        .unwrap();
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    backend.rollback_transaction().unwrap();
    writer
        .sql(
            "DROP STATISTICS replaced;
         CREATE STATISTICS replaced ON (id+3) FROM t",
            &[],
        )
        .unwrap();
    assert!(worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    let rows = writer
        .sql(
            "SELECT stxname FROM pg_statistic_ext JOIN pg_statistic_ext_data ON oid=stxoid
         WHERE stxrelid='t'::regclass",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["stxname"], uqa_core::Value::Str("retained".into()));
}

#[rstest::rstest]
fn explicit_analysis_supersedes_an_inflight_automatic_sample(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    backend.rollback_transaction().unwrap();
    writer.run_analyze(Some("t")).unwrap();
    assert!(!worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    assert_analysis_counters(&writer, 1, 0);
}

#[rstest::rstest]
fn column_changes_invalidate_an_inflight_automatic_sample(#[values(0, 1, 2)] provider: usize) {
    let (_directory, writer, worker) = sessions_for(provider);
    let backend = worker.storage.backend.as_ref().unwrap();
    backend.begin_read_transaction().unwrap();
    worker.refresh_pinned_transaction_snapshot().unwrap();
    let sampled = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    backend.rollback_transaction().unwrap();
    writer
        .sql("ALTER TABLE t RENAME COLUMN id TO renamed", &[])
        .unwrap();
    assert!(!worker
        .publish_automatic_analysis("public.t", sampled)
        .unwrap());
    let statistics = worker.column_stats("t").unwrap();
    assert_eq!(statistics["renamed"].row_count, 1);
    assert!(!statistics.contains_key("id"));
}

#[test]
fn statistics_commit_preserves_unpublished_document_id_reservations() {
    for promote in [false, true] {
        let (_directory, writer, worker) = sessions();
        writer
            .sql("CREATE TABLE entries (key TEXT PRIMARY KEY)", &[])
            .unwrap();
        writer.begin().unwrap();
        let first = writer.allocate_next_id("entries").unwrap();
        assert!(worker.run_automatic_analyze("public.t").unwrap());
        if promote {
            writer.prepare_explicit_transaction_writer().unwrap();
        } else {
            writer.refresh_explicit_statement_snapshot().unwrap();
        }
        let second = writer.allocate_next_id("entries").unwrap();
        assert_eq!(
            second,
            first + 1,
            "catalog refresh reused a reserved document ID (promote={promote})"
        );
        writer.rollback().unwrap();
    }
}

#[rstest::rstest]
fn an_empty_sample_keeps_the_insert_committed_before_its_publication_pending(
    #[values(0, 1, 2)] provider: usize,
) {
    let (_directory, writer, worker) = sessions_for(provider);
    writer.sql("TRUNCATE t", &[]).unwrap();
    worker.begin().unwrap();
    let sample = worker
        .collect_automatic_analysis("public.t")
        .unwrap()
        .unwrap();
    assert_eq!(sample.row_count, 0);
    writer
        .sql(
            "INSERT INTO t SELECT n FROM generate_series(1, 5000) AS g(n)",
            &[],
        )
        .unwrap();
    assert!(worker
        .publish_automatic_analysis("public.t", sample)
        .unwrap());
    worker.commit().unwrap();
    let catalog = worker.storage.catalog.as_ref().unwrap();
    let pending = MaintenanceState::load(catalog.as_ref(), "public.t").unwrap();
    assert!(
        pending.due(
            false,
            now_ms(),
            crate::statistics::value_size::FORMAT_VERSION
        ),
        "state: {pending:?}"
    );
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(
        catalog.load_column_stats("public.t").unwrap()[0].row_count,
        5000
    );
}

#[rstest::rstest]
fn insert_rows_survive_statistics_publication_during_input_evaluation(
    #[values(0, 1, 2)] provider: usize,
) {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::time::Duration;
    use uqa_core::Value;

    let (_directory, writer, worker) = sessions_for(provider);
    writer.sql("TRUNCATE t", &[]).unwrap();
    let worker = Arc::new(worker);
    let maintenance = Arc::downgrade(&worker);
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    writer
        .register_scalar_function("publish_statistics", move |arguments: &[Value]| {
            if observed.fetch_add(1, Ordering::AcqRel) == 2047 {
                // Only the publication races the paused INSERT. The worker must not time out while earlier input rows are still being evaluated.
                let worker = maintenance.upgrade().unwrap();
                let (completion, completed) = mpsc::sync_channel(1);
                let task = std::thread::spawn(move || {
                    assert!(worker.run_automatic_analyze("public.t").unwrap());
                    let catalog = worker.storage.catalog.as_ref().unwrap();
                    assert_eq!(
                        catalog.load_column_stats("public.t").unwrap()[0].row_count,
                        0
                    );
                    completion.send(()).unwrap();
                });
                let result = completed.recv_timeout(Duration::from_secs(30));
                if matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
                    panic!("statistics publication blocked behind the paused INSERT");
                }
                task.join().unwrap();
                result.unwrap();
            }
            Ok::<_, uqa_sql::SQLError>(arguments[0].clone())
        })
        .unwrap();
    writer
        .sql(
            "INSERT INTO t SELECT publish_statistics(n) FROM generate_series(1, 5000) AS g(n)",
            &[],
        )
        .unwrap();
    assert_eq!(calls.load(Ordering::Acquire), 5000);
    let rows = writer.sql("SELECT count(*) AS n FROM t", &[]).unwrap();
    assert_eq!(rows.rows[0]["n"], Value::Int(5000));
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    let catalog = worker.storage.catalog.as_ref().unwrap();
    let state = MaintenanceState::load(catalog.as_ref(), "public.t").unwrap();
    assert_eq!(
        catalog.load_column_stats("public.t").unwrap()[0].row_count,
        5000,
        "maintenance state: {state:?}"
    );
}

#[test]
fn copy_preserves_all_rows_when_statistics_commit_during_staging() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use uqa_core::Value;
    use uqa_sql::SQLError;

    let (directory, writer, worker) = sessions();
    let worker = Arc::new(worker);
    let maintenance = Arc::downgrade(&worker);
    let calls = Arc::new(AtomicUsize::new(0));
    let invoked = Arc::clone(&calls);
    writer
        .register_scalar_function("maintain_statistics", move |_: &[Value]| {
            if invoked.fetch_add(1, Ordering::AcqRel) == 1 {
                assert!(maintenance
                    .upgrade()
                    .unwrap()
                    .run_automatic_analyze("public.t")
                    .unwrap());
            }
            Ok::<_, SQLError>(Value::Int(0))
        })
        .unwrap();
    writer
        .sql(
            "CREATE TABLE entries (key TEXT PRIMARY KEY, marker INTEGER DEFAULT maintain_statistics())",
            &[],
        )
        .unwrap();
    writer.begin().unwrap();
    for input in [b"first\nsecond\n".as_slice(), b"third\nfourth\n".as_slice()] {
        assert_eq!(
            writer
                .copy_from("COPY entries (key) FROM STDIN", input)
                .unwrap(),
            2
        );
    }
    writer.commit().unwrap();
    assert_eq!(calls.load(Ordering::Acquire), 4);
    let expected = ["first", "fourth", "second", "third"].map(|key| Value::Str(key.to_string()));
    let rows = writer
        .sql("SELECT key FROM entries ORDER BY key", &[])
        .unwrap();
    assert_eq!(
        rows.rows
            .iter()
            .map(|row| row["key"].clone())
            .collect::<Vec<_>>(),
        expected
    );
    // The scheduling hook is process-local; persist only ordinary SQL defaults
    // before testing the independent reopen boundary.
    writer
        .sql("ALTER TABLE entries ALTER COLUMN marker DROP DEFAULT", &[])
        .unwrap();
    drop(writer);
    drop(worker);
    let reopened = Engine::open(&directory.path().join("statistics.db")).unwrap();
    let rows = reopened
        .sql("SELECT key FROM entries ORDER BY key", &[])
        .unwrap();
    assert_eq!(
        rows.rows
            .iter()
            .map(|row| row["key"].clone())
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn full_and_automatic_analysis_bound_wide_values_without_changing_rows() {
    use uqa_core::Value;
    use uqa_sql::SQLParam;

    for automatic in [false, true] {
        let (_directory, writer, worker) = sessions();
        writer
            .sql(
                "CREATE TABLE payloads (id INTEGER PRIMARY KEY, body TEXT)",
                &[],
            )
            .unwrap();
        let large = "synthetic payload ".repeat(10_000);
        writer.begin().unwrap();
        for id in 0..8 {
            let body = match id {
                0..=2 => Value::Str("common".into()),
                3 => Value::Null,
                _ => Value::Str(format!("{id}:{large}")),
            };
            writer
                .sql(
                    "INSERT INTO payloads VALUES ($1, $2)",
                    &[SQLParam::scalar(Value::Int(id)), SQLParam::scalar(body)],
                )
                .unwrap();
        }
        writer.commit().unwrap();
        if automatic {
            assert!(worker.run_automatic_analyze("public.payloads").unwrap());
        } else {
            worker.run_analyze(Some("payloads")).unwrap();
        }
        let stats = worker.column_stats("payloads").unwrap();
        let body = &stats["body"];
        assert_eq!(body.row_count, 8);
        assert_eq!(body.null_count, 1);
        assert_eq!(body.distinct_count, 5);
        assert_eq!(body.mcv_values, [Value::Str("common".into())]);
        assert_eq!(body.mcv_frequencies, [3.0 / 8.0]);
        assert_eq!(body.correlation, Some(1.0));
        assert!(body
            .histogram
            .iter()
            .all(crate::statistics::value_size::accepts));
        assert!(serde_json::to_string(&body.histogram).unwrap().len() < 100);
        let persisted = worker
            .storage
            .catalog
            .as_ref()
            .unwrap()
            .load_column_stats("public.payloads")
            .unwrap();
        let persisted = persisted
            .iter()
            .find(|row| row.column_name == "body")
            .unwrap();
        assert!(persisted.histogram_json.len() + persisted.mcv_values_json.len() < 100);
        assert_eq!(
            writer
                .sql("SELECT body FROM payloads WHERE id = 7", &[])
                .unwrap()
                .rows[0]["body"],
            Value::Str(format!("7:{large}"))
        );
        assert!(
            !worker.run_automatic_analyze("public.payloads").unwrap(),
            "clean bounded statistics must not be recollected every poll"
        );
    }
}

#[test]
fn legacy_wide_statistics_are_bounded_on_reopen_and_replaced_without_new_writes() {
    use uqa_storage::ColumnStatsInput;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy-wide-statistics.db");
    {
        let writer = Engine::open(&path).unwrap();
        writer.drive_statistics_manually();
        writer
            .sql(
                "CREATE TABLE items (body TEXT); INSERT INTO items VALUES ('current')",
                &[],
            )
            .unwrap();
        let huge = serde_json::to_string(&"synthetic legacy statistics ".repeat(50_000)).unwrap();
        let histogram = format!("[{huge},{huge}]");
        let catalog = writer.storage.catalog.as_ref().unwrap();
        catalog
            .save_column_stats(ColumnStatsInput {
                table_name: "public.items",
                column_name: "body",
                distinct_count: 1,
                null_count: 0,
                min_value: Some(&huge),
                max_value: Some(&huge),
                row_count: 1,
                histogram_json: &histogram,
                mcv_values_json: &format!("[{huge}]"),
                mcv_frequencies_json: "[1.0]",
            })
            .unwrap();
        catalog
            .set_metadata(
                &MaintenanceState::key("public.items"),
                r#"{"generation":1,"changes":0,"analyzed_rows":1}"#,
            )
            .unwrap();
    }
    let reader = Engine::open(&path).unwrap();
    reader.drive_statistics_manually();
    let table = reader.require_table("items").unwrap();
    let original = table.column_stats.snapshot();
    let stats = &original["body"];
    assert_eq!(stats.row_count, 1);
    assert_eq!(stats.distinct_count, 1);
    assert!(stats.min_value.is_none() && stats.max_value.is_none());
    assert!(
        stats.histogram.is_empty()
            && stats.mcv_values.is_empty()
            && stats.mcv_frequencies.is_empty()
    );
    assert!(reader.run_automatic_analyze("public.items").unwrap());
    let refreshed = reader.column_stats("items").unwrap();
    assert_eq!(
        refreshed["body"].min_value,
        Some(uqa_core::Value::Str("current".into()))
    );
    assert!(!reader.run_automatic_analyze("public.items").unwrap());
    let saved = reader
        .storage
        .catalog
        .as_ref()
        .unwrap()
        .load_column_stats("public.items")
        .unwrap();
    assert!(saved[0].histogram_json.len() < 100);
}

#[rstest::rstest]
fn writes_committed_after_statistics_staging_remain_due(
    #[values(0, 1, 2)] provider: usize,
    #[values(false, true)] undo_sample: bool,
    #[values(false, true)] automatic: bool,
) {
    let (_directory, writer, worker) = sessions_for(provider);
    writer.sql("TRUNCATE t", &[]).unwrap();
    worker.begin().unwrap();
    worker.sql("SAVEPOINT before_sample", &[]).unwrap();
    if automatic {
        let sample = worker
            .collect_automatic_analysis("public.t")
            .unwrap()
            .unwrap();
        assert_eq!(sample.row_count, 0);
        assert!(worker
            .publish_automatic_analysis("public.t", sample)
            .unwrap());
    } else {
        worker.run_analyze(Some("t")).unwrap();
    }
    writer
        .sql(
            "INSERT INTO t SELECT n FROM generate_series(1, 5000) AS g(n)",
            &[],
        )
        .unwrap();
    if undo_sample {
        worker.sql("ROLLBACK TO before_sample", &[]).unwrap();
    }
    worker.commit().unwrap();
    let catalog = worker.storage.catalog.as_deref().unwrap();
    let pending = MaintenanceState::load(catalog, "public.t").unwrap();
    assert!(
        pending.due(
            false,
            now_ms(),
            crate::statistics::value_size::FORMAT_VERSION
        ),
        "late writes were lost from statistics maintenance: {pending:?}"
    );
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_eq!(
        catalog.load_column_stats("public.t").unwrap()[0].row_count,
        5000
    );
}

#[rstest::rstest]
fn automatic_analysis_after_truncate_resets_only_the_changes_since_analysis(
    #[values(0, 1, 2)] provider: usize,
) {
    use uqa_core::Value;
    let (_dir, writer, worker) = sessions_for(provider);
    writer
        .sql(
            "INSERT INTO t VALUES (2),(3); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    writer.sql("BEGIN; TRUNCATE t; INSERT INTO t VALUES (4); SELECT pg_stat_force_next_flush(); COMMIT", &[]).unwrap();
    let check = |changed| {
        let counts = writer
            .sql(
                "SELECT pg_stat_get_mod_since_analyze('t'::regclass) AS modified,
                    pg_stat_get_live_tuples('t'::regclass) AS live,
                    pg_stat_get_tuples_inserted('t'::regclass) AS inserted,
                    pg_stat_get_ins_since_vacuum('t'::regclass) AS new_rows",
                &[],
            )
            .unwrap();
        assert_eq!(counts.rows[0]["modified"], Value::Int(changed));
        assert_eq!(counts.rows[0]["live"], Value::Int(1));
        assert_eq!(counts.rows[0]["inserted"], Value::Int(4));
        assert_eq!(counts.rows[0]["new_rows"], Value::Int(1));
    };
    assert_analysis_counters(&writer, 0, 0);
    check(4);
    assert!(worker.run_automatic_analyze("public.t").unwrap());
    assert_analysis_counters(&writer, 0, 1);
    check(0);
    assert!(!worker.run_automatic_analyze("public.t").unwrap());
    assert_analysis_counters(&writer, 0, 1);
}

fn assert_analysis_counters(writer: &Engine, manual: i64, automatic: i64) {
    use uqa_core::Value;
    let current = writer
        .sql(
            "SELECT pg_stat_get_analyze_count('t'::regclass) AS manual,
                pg_stat_get_autoanalyze_count('t'::regclass) AS automatic,
                pg_stat_get_last_autoanalyze_time('t'::regclass) IS NOT NULL AS recorded,
                pg_stat_get_total_autoanalyze_time('t'::regclass) > 0 AS elapsed",
            &[],
        )
        .unwrap()
        .rows
        .remove(0);
    assert_eq!(current["manual"], Value::Int(manual));
    assert_eq!(current["automatic"], Value::Int(automatic));
    assert_eq!(current["recorded"], Value::Bool(automatic != 0));
    assert_eq!(current["elapsed"], Value::Bool(automatic != 0));
}

#[rstest::rstest]
fn automatic_analysis_uses_the_committed_relation_options(#[values(0, 1, 2)] provider: usize) {
    let (_directory, db, worker) = sessions_for(provider);
    db.sql(
        "CREATE TABLE article(id int) WITH (autovacuum_enabled=false,
            autovacuum_analyze_threshold=3, autovacuum_analyze_scale_factor=0.25);
            INSERT INTO article SELECT i FROM generate_series(1,4) AS g(i)",
        &[],
    )
    .unwrap();
    let analyze = || worker.run_automatic_analyze("public.article").unwrap();
    assert!(!analyze());
    db.sql("ANALYZE article; UPDATE article SET id=id+1", &[])
        .unwrap();
    assert_eq!(committed_changes(&db, "public.article"), Some(4));
    assert!(!analyze());
    db.sql("BEGIN;ALTER TABLE article SET (autovacuum_enabled=true,autovacuum_analyze_threshold=0);ROLLBACK;
            ALTER TABLE article ALTER COLUMN id SET STATISTICS 7;
            ALTER TABLE article RESET (autovacuum_enabled)",&[]).unwrap();
    assert!(!analyze());
    db.sql("INSERT INTO article VALUES(7)", &[]).unwrap();
    assert!(analyze());
    assert!(!analyze());
    db.sql("ALTER TABLE article SET (autovacuum_enabled=off,autovacuum_analyze_threshold=0,autovacuum_analyze_scale_factor=0.0);
            INSERT INTO article VALUES(8)",&[]).unwrap();
    assert!(!analyze());
    db.sql("ALTER TABLE article SET(autovacuum_enabled=yes)", &[])
        .unwrap();
    assert!(analyze());
    db.sql("ALTER TABLE article RESET(autovacuum_enabled,autovacuum_analyze_threshold,autovacuum_analyze_scale_factor);
            UPDATE article SET id=id+1",&[]).unwrap();
    assert!(!analyze());
}
