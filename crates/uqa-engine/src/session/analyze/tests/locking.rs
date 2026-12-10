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
fn analyze_reports_multiple_sample_blocks_until_publication_or_cancellation(
    #[case] provider: usize,
    #[values(false, true)] automatic: bool,
    #[values(false, true)] cancel: bool,
) {
    let (_directory, blocker, observer) = sessions(provider);
    blocker
        .sql(
            "CREATE TABLE sample_parent(id integer);
        CREATE TABLE sample_child() INHERITS(sample_parent);
        INSERT INTO sample_parent VALUES (1); INSERT INTO sample_child VALUES (2);
        CREATE PROCEDURE analyze_available_sample() LANGUAGE plpgsql AS
            $$BEGIN ANALYZE (SKIP_LOCKED) sample_parent; END$$",
            &[],
        )
        .unwrap();
    // Independent durable allocators start each session on a fresh block. For a
    // serialized allocator, publish the end of the first block before inserting.
    blocker
        .with_storage_maintenance_scope(|engine| {
            let parent = engine.try_table("public.sample_parent")?.unwrap();
            if let Some(catalog) = engine.serialized_tuple_catalog(&parent) {
                engine.prepare_storage_maintenance_writer()?;
                parent.document_id_namespace().seed_serialized_tuple_end(
                    catalog,
                    uqa_storage::TupleLocation::new(0, uqa_storage::TupleLocation::MAX_OFFSET)
                        .unwrap(),
                )?;
            }
            Ok(())
        })
        .unwrap();
    observer
        .sql("INSERT INTO sample_parent VALUES (3)", &[])
        .unwrap();
    let positions = observer
        .sql(
            "SELECT ctid::text AS position FROM ONLY sample_parent ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(positions.rows.len(), 2);
    assert_eq!(positions.rows[0]["position"], Value::Str("(0,1)".into()));
    assert_eq!(positions.rows[1]["position"], Value::Str("(1,1)".into()));
    let worker = if automatic {
        let storage = blocker.storage.provider.as_ref().unwrap();
        Engine::from_maintenance_session(
            storage.open_session().unwrap(),
            Arc::clone(storage),
            &blocker.extensions,
            Arc::clone(&blocker.row_locks),
            Arc::clone(&blocker.notification_hub),
        )
        .unwrap()
    } else {
        blocker.new_session().unwrap()
    };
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
    let work = thread::spawn(move || {
        if automatic {
            worker
                .run_automatic_analyze("public.sample_parent")
                .map_err(|error| {
                    uqa_sql::catalog::errors::storage_error("automatic ANALYZE", &error)
                })
        } else {
            worker.sql("ANALYZE ONLY sample_parent", &[]).map(|_| true)
        }
    });
    let waited = wait_for_relation(&blocker, session, relation, || work.is_finished());
    let query = format!(
        "SELECT a.backend_type,p.relid='sample_parent'::regclass AS target,
               p.phase,p.sample_blks_total,p.sample_blks_scanned
          FROM pg_catalog.pg_stat_progress_analyze p JOIN pg_catalog.pg_stat_activity a USING(pid)
         WHERE p.pid={pid}"
    );
    let observation = observer.sql(&query, &[]);
    let skipped = observer.sql("SET lock_timeout='2s'; CALL analyze_available_sample();
        SELECT count(*) AS distributions FROM pg_stats WHERE schemaname='public' AND tablename='sample_parent' AND attname='id'", &[]);
    let notices = observer.take_sql_notices();
    if cancel {
        token.cancel();
    } else {
        blocker.sql("COMMIT", &[]).unwrap();
    }
    let completed = work.join().unwrap();
    if cancel {
        blocker.sql("COMMIT", &[]).unwrap();
        assert_eq!(completed.unwrap_err().sqlstate(), Some("57014"));
    } else {
        assert!(completed.unwrap());
    }
    assert!(waited);
    assert_eq!(skipped.unwrap().rows[0]["distributions"], Value::Int(0));
    assert_eq!(
        notices,
        [uqa_sql::SQLNotice::warning(
            "skipping analyze of \"sample_parent\" --- lock not available",
        )
        .with_sqlstate("55P03")]
    );
    let rows = observation.unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["backend_type"],
        Value::Str(
            if automatic {
                "autovacuum worker"
            } else {
                "client backend"
            }
            .into()
        )
    );
    assert_eq!(rows[0]["target"], Value::Bool(true));
    assert_eq!(
        rows[0]["phase"],
        Value::Str("acquiring inherited sample rows".into())
    );
    assert_eq!(rows[0]["sample_blks_total"], Value::Int(2));
    assert_eq!(rows[0]["sample_blks_scanned"], Value::Int(2));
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

fn commit_drop_during_lookup(
    owner: &Engine,
    analyst: Engine,
    relation: u64,
    statement: String,
) -> (Engine, Result<uqa_sql::SQLResult, uqa_sql::SQLError>) {
    let session = analyst.session_id;
    let cancel = analyst.cancellation_token();
    let (send, done) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = analyst.sql(&statement, &[]);
        let _ = send.send(result);
        analyst
    });
    let waited = wait_for_relation(owner, session, relation, || worker.is_finished());
    owner.sql("COMMIT", &[]).unwrap();
    let result = done.recv_timeout(Duration::from_secs(30));
    if result.is_err() {
        cancel.cancel();
    }
    let analyst = worker.join().unwrap();
    assert!(waited, "maintenance lookup bypassed the uncommitted drop");
    (analyst, result.unwrap())
}

#[rstest::rstest]
#[case::sqlite_native(0)]
#[case::sqlite_kv(1)]
#[case::redb(2)]
fn maintenance_rechecks_the_original_search_path_after_waiting_for_drop(
    #[case] provider: usize,
    #[values("ANALYZE", "VACUUM ANALYZE")] command: &str,
    #[values(false, true)] qualified: bool,
) {
    let (_directory, owner, analyst) = sessions(provider);
    owner
        .sql(
            "CREATE SCHEMA front; CREATE SCHEMA fallback;
         CREATE TABLE front.t (v int); CREATE TABLE fallback.t (v int);
         INSERT INTO fallback.t VALUES (1), (2)",
            &[],
        )
        .unwrap();
    analyst
        .sql("SET search_path TO front, fallback", &[])
        .unwrap();
    let relation = owner.sql_relation_lock_key("front.t").unwrap();
    owner.sql("BEGIN; DROP TABLE front.t", &[]).unwrap();
    let name = if qualified { "front.t" } else { "t" };
    let (analyst, result) =
        commit_drop_during_lookup(&owner, analyst, relation, format!("{command} {name}"));
    let catalog = analyst.storage.catalog.as_ref().unwrap();
    let statistics = catalog.load_column_stats("fallback.t").unwrap();
    if qualified {
        assert_eq!(result.unwrap_err().sqlstate(), Some("42P01"));
        assert!(statistics.is_empty());
    } else {
        result.unwrap();
        assert_eq!(statistics.len(), 1);
        assert_eq!(statistics[0].row_count, 2);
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
            let (second, result) =
                commit_drop_during_lookup(&first, second, relation, "ANALYZE t".into());
            if replace {
                result.unwrap();
                assert_eq!(persisted_rows(&second), 2);
            } else {
                assert_eq!(result.unwrap_err().sqlstate(), Some("42P01"));
            }
        }
    }
}

#[rstest::rstest]
#[case::sqlite_native(0)]
#[case::sqlite_kv(1)]
#[case::redb(2)]
fn scheduled_analysis_skips_a_removed_schema_and_named_analysis_reports_it(
    #[case] provider: usize,
) {
    let (_directory, owner, analyst) = sessions(provider);
    owner
        .sql(
            "CREATE SCHEMA scheduled; CREATE TABLE scheduled.t (v int)",
            &[],
        )
        .unwrap();
    analyst.sql("ANALYZE scheduled.t", &[]).unwrap();
    owner.sql("DROP SCHEMA scheduled CASCADE", &[]).unwrap();
    assert!(!analyst.run_automatic_analyze("scheduled.t").unwrap());
    let error = analyst.sql("ANALYZE scheduled.t", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("3F000"));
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
