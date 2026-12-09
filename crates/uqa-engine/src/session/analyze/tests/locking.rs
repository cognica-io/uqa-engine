//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Analysis locks precede physical writes and follow SQL transaction/savepoint scope.

use super::*;
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn wait_for_relation(
    writer: &Engine,
    session: u64,
    relation: u64,
    finished: impl Fn() -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !writer.row_locks.waiting_for_relation(session, relation)
        && !finished()
        && Instant::now() < deadline
    {
        thread::yield_now();
    }
    writer.row_locks.waiting_for_relation(session, relation)
}

#[rstest::rstest]
#[case::sqlite_native(0)]
#[case::sqlite_kv(1)]
#[case::redb(2)]
fn automatic_analyze_reports_the_inherited_sample_until_publication_or_cancellation(
    #[case] provider: usize,
    #[values(false, true)] cancel: bool,
) {
    let (_directory, blocker, observer) = sessions(provider);
    blocker
        .sql(
            "CREATE TABLE sample_parent(id integer);
        CREATE TABLE sample_child() INHERITS(sample_parent);
        INSERT INTO sample_parent VALUES (1); INSERT INTO sample_child VALUES (2)",
            &[],
        )
        .unwrap();
    let storage = blocker.storage.provider.as_ref().unwrap();
    let worker = Engine::from_maintenance_session(
        storage.open_session().unwrap(),
        Arc::clone(storage),
        &blocker.extensions,
        Arc::clone(&blocker.row_locks),
        Arc::clone(&blocker.notification_hub),
    )
    .unwrap();
    let pid = worker.backend_process_id();
    let session = worker.session_id;
    let token = worker.cancellation_token();
    let relation = blocker
        .sql_relation_lock_key("public.sample_child")
        .unwrap();
    blocker
        .sql(
            "BEGIN; LOCK TABLE ONLY sample_child IN ACCESS EXCLUSIVE MODE",
            &[],
        )
        .unwrap();
    let work = thread::spawn(move || worker.run_automatic_analyze("public.sample_parent"));
    let waited = wait_for_relation(&blocker, session, relation, || work.is_finished());
    let query = format!(
        "SELECT a.backend_type,p.relid='sample_parent'::regclass AS target,
               p.phase,p.sample_blks_total,p.sample_blks_scanned
          FROM pg_catalog.pg_stat_progress_analyze p JOIN pg_catalog.pg_stat_activity a USING(pid)
         WHERE p.pid={pid}"
    );
    let observation = observer.sql(&query, &[]);
    if cancel {
        token.cancel();
    } else {
        blocker.sql("COMMIT", &[]).unwrap();
    }
    let completed = work.join().unwrap();
    if cancel {
        blocker.sql("COMMIT", &[]).unwrap();
        let error = completed.unwrap_err();
        assert_eq!(
            uqa_sql::catalog::errors::storage_error("automatic ANALYZE", &error).sqlstate(),
            Some("57014")
        );
    } else {
        assert!(completed.unwrap());
    }
    assert!(waited);
    let rows = observation.unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["backend_type"],
        Value::Str("autovacuum worker".into())
    );
    assert_eq!(rows[0]["target"], Value::Bool(true));
    assert_eq!(
        rows[0]["phase"],
        Value::Str("acquiring inherited sample rows".into())
    );
    assert_eq!(rows[0]["sample_blks_total"], Value::Int(1));
    assert_eq!(rows[0]["sample_blks_scanned"], Value::Int(1));
    assert!(observer.sql(&query, &[]).unwrap().rows.is_empty());
}

#[test]
fn competing_analysis_waits_until_commit_rollback_or_savepoint_undo() {
    for provider in 0..3 {
        for finish in ["COMMIT", "ROLLBACK", "ROLLBACK TO before_analysis"] {
            let (_directory, first, second) = sessions(provider);
            let relation = first.sql_relation_lock_key("public.t").unwrap();
            first
                .sql("BEGIN READ ONLY; SAVEPOINT before_analysis; ANALYZE t", &[])
                .unwrap();
            let session = second.session_id;
            let cancel = second.runtime.cancellation.clone();
            let (send, done) = mpsc::channel();
            let worker = thread::spawn(move || {
                let result = second.sql("ANALYZE t", &[]);
                let _ = send.send(result);
                second
            });
            let waited = wait_for_relation(&first, session, relation, || worker.is_finished());
            let released = first.sql(finish, &[]);
            let result = done.recv_timeout(Duration::from_secs(30));
            if result.is_err() {
                cancel.cancel();
            }
            let second = worker.join().unwrap();
            released.unwrap();
            assert!(
                waited,
                "provider {provider}, {finish}: analysis bypassed the existing lock"
            );
            result
                .expect("analysis did not finish after lock release")
                .unwrap();
            assert_eq!(persisted_rows(&second), 1);
            if finish.starts_with("ROLLBACK TO") {
                assert_eq!(first.transaction_depth(), 1);
                first.sql("ROLLBACK", &[]).unwrap();
            }
        }
    }
}

#[test]
fn cancelling_a_waiting_analysis_preserves_its_sqlstate_and_releases_its_scope() {
    for provider in 0..3 {
        let (_directory, first, second) = sessions(provider);
        let relation = first.sql_relation_lock_key("public.t").unwrap();
        first.sql("BEGIN; ANALYZE t", &[]).unwrap();
        let session = second.session_id;
        let cancel = second.runtime.cancellation.clone();
        let (send, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = second.sql("ANALYZE t", &[]);
            let _ = send.send(result);
            second
        });
        let waited = wait_for_relation(&first, session, relation, || worker.is_finished());
        cancel.cancel();
        let result = done.recv_timeout(Duration::from_secs(30));
        first.sql("COMMIT", &[]).unwrap();
        let second = worker.join().unwrap();
        assert!(waited, "provider {provider}: analysis did not wait");
        assert_eq!(result.unwrap().unwrap_err().sqlstate(), Some("57014"));
        assert_eq!(second.transaction_depth(), 0);
        assert!(!first.row_locks.waiting_for_relation(session, relation));
        first.sql("ANALYZE t", &[]).unwrap();
    }
}

#[test]
fn named_analysis_rechecks_a_drop_or_replacement_while_acquiring_its_binding_lock() {
    for provider in 0..3 {
        for replace in [false, true] {
            let (_directory, first, second) = sessions(provider);
            let relation = first.sql_relation_lock_key("public.t").unwrap();
            first.sql("BEGIN; DROP TABLE t", &[]).unwrap();
            if replace {
                first
                    .sql(
                        "CREATE TABLE t (v INTEGER); INSERT INTO t VALUES (20), (30)",
                        &[],
                    )
                    .unwrap();
            }
            let session = second.session_id;
            let cancel = second.runtime.cancellation.clone();
            let (send, done) = mpsc::channel();
            let worker = thread::spawn(move || {
                let result = second.sql("ANALYZE t", &[]);
                let _ = send.send(result);
                second
            });
            let waited = wait_for_relation(&first, session, relation, || worker.is_finished());
            first.sql("COMMIT", &[]).unwrap();
            let result = done.recv_timeout(Duration::from_secs(30));
            if result.is_err() {
                cancel.cancel();
            }
            let second = worker.join().unwrap();
            assert!(waited, "provider {provider}: name binding bypassed DROP");
            let result = result.unwrap();
            if replace {
                result.unwrap();
                assert_eq!(persisted_rows(&second), 2);
            } else {
                assert_eq!(result.unwrap_err().sqlstate(), Some("42P01"));
            }
        }
    }
}

#[test]
fn automatic_analysis_acquires_its_relation_lock_before_sampling() {
    for provider in 0..3 {
        let (_directory, first, second) = sessions(provider);
        let relation = first.sql_relation_lock_key("public.t").unwrap();
        first.sql("BEGIN; ANALYZE t", &[]).unwrap();
        let session = second.session_id;
        let cancel = second.runtime.cancellation.clone();
        let (send, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = second.run_automatic_analyze("public.t");
            let _ = send.send(result);
            second
        });
        let waited = wait_for_relation(&first, session, relation, || worker.is_finished());
        first.sql("COMMIT", &[]).unwrap();
        let result = done.recv_timeout(Duration::from_secs(30));
        if result.is_err() {
            cancel.cancel();
        }
        let second = worker.join().unwrap();
        assert!(
            waited,
            "provider {provider}: automatic sampling bypassed a competing analysis"
        );
        assert!(!result.unwrap().unwrap());
        assert_eq!(second.transaction_depth(), 0);
    }
}

#[test]
fn schema_rename_waits_for_member_statistics_and_refreshes_after_release() {
    for provider in 0..3 {
        for commit in [false, true] {
            let (_directory, first, second) = sessions(provider);
            let relation = first.sql_relation_lock_key("public.t").unwrap();
            first
                .sql("BEGIN; INSERT INTO t VALUES (20); ANALYZE t", &[])
                .unwrap();
            let session = second.session_id;
            let cancel = second.runtime.cancellation.clone();
            let (send, done) = mpsc::channel();
            let worker = thread::spawn(move || {
                let result = second.sql("ALTER SCHEMA public RENAME TO renamed", &[]);
                let _ = send.send(result);
                second
            });
            let waited = wait_for_relation(&first, session, relation, || worker.is_finished());
            let released = first.sql(if commit { "COMMIT" } else { "ROLLBACK" }, &[]);
            let result = done.recv_timeout(Duration::from_secs(30));
            if result.is_err() {
                cancel.cancel();
            }
            let second = worker.join().unwrap();
            assert!(
                waited,
                "provider {provider}, commit={commit}: schema rename bypassed member statistics"
            );
            released.unwrap();
            result.unwrap().unwrap();
            let catalog = second.storage.catalog.as_ref().unwrap();
            assert!(catalog.load_column_stats("public.t").unwrap().is_empty());
            let expected = if commit { 2 } else { 1 };
            assert_eq!(
                catalog.load_column_stats("renamed.t").unwrap()[0].row_count,
                expected
            );
            let count = second
                .sql("SELECT count(*) AS n FROM renamed.t", &[])
                .unwrap();
            assert_eq!(count.rows.len(), 1);
            assert_eq!(count.rows[0]["n"], Value::Int(expected));
            second
                .sql("ALTER SCHEMA renamed RENAME TO public", &[])
                .unwrap();
            assert_eq!(persisted_rows(&second), expected);
        }
    }
}
