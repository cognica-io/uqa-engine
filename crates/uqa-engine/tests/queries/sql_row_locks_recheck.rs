//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 tuple-recheck, candidate-preservation, and cross-process row-lock coverage.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Arc, Barrier,
};
use std::time::{Duration, Instant};

use uqa_core::Value;
use uqa_engine::{Engine, SQLFunctionOptions, SQLFunctionVolatility};

use super::sql_row_locks::{seed_accounts, sqlstate};

#[path = "sql_row_locks_recheck/basic.rs"]
mod basic;
#[path = "sql_row_locks_recheck/native_queues.rs"]
mod native_queues;
#[path = "sql_row_locks_recheck/nested_frames.rs"]
mod nested_frames;
#[path = "sql_row_locks_recheck/update_chains.rs"]
mod update_chains;
#[path = "sql_row_locks_recheck/writer_order.rs"]
mod writer_order;

/// Child half of the cross-process coordination test. Runs only when the parent test re-executes this binary with the handshake environment set; otherwise it passes vacuously.
#[test]
fn cross_process_lock_holder_child() {
    let Ok(database) = std::env::var("UQA_CROSS_LOCK_CHILD_DB") else {
        return;
    };
    let handshake = std::path::PathBuf::from(std::env::var("UQA_CROSS_LOCK_CHILD_DIR").unwrap());
    let engine = Engine::open(std::path::Path::new(&database)).unwrap();
    engine.sql("BEGIN; SAVEPOINT row_mark", &[]).unwrap();
    engine
        .sql("SELECT id FROM accounts WHERE id = 1 FOR UPDATE", &[])
        .unwrap();
    publish_file_contents(
        &handshake.join("child-holds-lock"),
        engine.backend_process_id().to_string(),
    );
    let release = handshake.join("release-child");
    let deadline = Instant::now() + crate::waits::COMPLETION;
    while !release.exists() {
        assert!(Instant::now() < deadline, "parent never released the child");
        std::thread::sleep(Duration::from_millis(20));
    }
    engine
        .sql("UPDATE accounts SET balance = 901 WHERE id = 1", &[])
        .unwrap();
    engine.sql("COMMIT", &[]).unwrap();
}

fn spawn_cross_process_child(
    test_name: &str,
    database: &std::path::Path,
    handshake: &std::path::Path,
) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("--include-ignored")
        .arg(test_name)
        .arg("--nocapture")
        .env("UQA_CROSS_LOCK_CHILD_DB", database)
        .env("UQA_CROSS_LOCK_CHILD_DIR", handshake)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap()
}

fn wait_for_file(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "handshake file {} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_file_contents(path: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match std::fs::read_to_string(path) {
            Ok(contents) if !contents.is_empty() => return contents,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("failed to read handshake file {}: {error}", path.display()),
        }
        assert!(
            Instant::now() < deadline,
            "handshake file {} never received contents",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn publish_file_contents(path: &std::path::Path, contents: impl AsRef<[u8]>) {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, contents).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

fn cancel_access_exclusive_wait(engine: &Engine, child_pid: i32) {
    let relation_waiter = engine.new_session().unwrap();
    relation_waiter.sql("BEGIN", &[]).unwrap();
    let relation_pid = relation_waiter.backend_process_id();
    let cancellation = relation_waiter.cancellation_token();
    let relation_thread = std::thread::spawn(move || {
        let result = relation_waiter.sql("LOCK TABLE accounts IN ACCESS EXCLUSIVE MODE", &[]);
        (relation_waiter, result)
    });
    let relation_observed = crate::waits::blocked_by(engine, relation_pid, child_pid, || {
        relation_thread.is_finished()
    });
    cancellation.cancel();
    let (relation_waiter, cancelled) = relation_thread.join().unwrap();
    assert!(relation_observed, "the idle child held a relation lock");
    assert_eq!(sqlstate(&cancelled.unwrap_err()), "57014");
    let cleared = engine
        .sql(
            "SELECT cardinality(pg_catalog.pg_blocking_pids($1::integer)) AS blockers",
            &[uqa_sql::SQLParam::Scalar(Value::Int(i64::from(
                relation_pid,
            )))],
        )
        .unwrap();
    assert_eq!(cleared.rows[0]["blockers"], Value::Int(0));
    relation_waiter.reset_cancellation();
    relation_waiter.sql("ROLLBACK", &[]).unwrap();
}

fn assert_subtransaction_wait(xids: &[uqa_sql::ResultRow], child_pid: i32, waiter_pid: i32) {
    assert_eq!(xids.len(), 3);
    for granted in &xids[..2] {
        assert_eq!(granted["pid"], Value::Int(i64::from(child_pid)));
        assert_eq!(granted["mode"], Value::Str("ExclusiveLock".into()));
        assert_eq!(granted["waiting"], Value::Bool(false));
    }
    assert_ne!(xids[0]["transactionid"], xids[1]["transactionid"]);
    assert_eq!(xids[1]["transactionid"], xids[2]["transactionid"]);
    assert_eq!(xids[2]["pid"], Value::Int(i64::from(waiter_pid)));
    assert_eq!(xids[2]["mode"], Value::Str("ShareLock".into()));
    assert_eq!(xids[2]["waiting"], Value::Bool(true));
}

#[rstest::rstest]
#[case::commit(false)]
#[case::process_exit(true)]
fn separate_processes_coordinate_row_locks(#[case] exit_holding_row: bool) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("cross-process.db");
    {
        let engine = Engine::open(&database).unwrap();
        seed_accounts(&engine);
    }
    let mut child = spawn_cross_process_child(
        "queries::sql_row_locks_recheck::cross_process_lock_holder_child",
        &database,
        directory.path(),
    );
    let child_pid = wait_for_file_contents(&directory.path().join("child-holds-lock"))
        .parse::<i32>()
        .unwrap();

    let engine = Engine::open(&database).unwrap();
    let error = engine
        .sql(
            "SELECT id FROM accounts WHERE id = 1 FOR UPDATE NOWAIT",
            &[],
        )
        .unwrap_err();
    assert_eq!(sqlstate(&error), "55P03");
    let skipped = engine
        .sql(
            "SELECT id FROM accounts WHERE id <= 2 ORDER BY id FOR UPDATE SKIP LOCKED",
            &[],
        )
        .unwrap();
    assert_eq!(
        skipped
            .rows
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>(),
        vec![Value::Int(2)]
    );

    cancel_access_exclusive_wait(&engine, child_pid);

    let (done_tx, done_rx) = mpsc::channel();
    let waiter = Engine::open(&database).unwrap();
    let waiter_pid = waiter.backend_process_id();
    let waiting_thread = std::thread::spawn(move || {
        done_tx
            .send(waiter.sql(
                "SELECT id, balance FROM accounts WHERE id = 1 FOR UPDATE",
                &[],
            ))
            .unwrap();
    });
    let observed = crate::waits::blocked_by(&engine, waiter_pid, child_pid, || {
        waiting_thread.is_finished()
    });
    let tuple_grant = engine.sql(
        "SELECT pid, mode, page, tuple FROM pg_locks WHERE locktype = 'tuple' AND relation = 'accounts'::regclass AND granted AND NOT fastpath AND waitstart IS NULL",
        &[],
    );
    let xid_locks = engine.sql(
        "SELECT pid, transactionid, mode, granted, waitstart IS NOT NULL AS waiting FROM pg_locks WHERE locktype='transactionid' AND NOT fastpath ORDER BY granted DESC, transactionid::text::bigint", &[]);
    if exit_holding_row {
        child.kill().unwrap();
    } else {
        std::fs::write(directory.path().join("release-child"), b"1").unwrap();
    }
    let result = done_rx
        .recv_timeout(Duration::from_secs(20))
        .unwrap()
        .unwrap();
    waiting_thread.join().unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(
        result.rows[0]["balance"],
        Value::Int(if exit_holding_row { 100 } else { 901 })
    );
    assert_eq!(child.wait().unwrap().success(), !exit_holding_row);
    assert_subtransaction_wait(&xid_locks.unwrap().rows, child_pid, waiter_pid);
    assert!(engine
        .sql(
            "SELECT pid FROM pg_locks WHERE locktype='transactionid'",
            &[]
        )
        .unwrap()
        .rows
        .is_empty());
    let locks = tuple_grant.unwrap().rows;
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0]["pid"], Value::Int(i64::from(waiter_pid)));
    assert_eq!(locks[0]["mode"], Value::Str("AccessExclusiveLock".into()));
    assert_eq!(locks[0]["page"], Value::Int(0));
    assert_eq!(locks[0]["tuple"], Value::Int(1));
    assert!(
        observed,
        "the waiting row lock did not report the child backend PID"
    );
    assert!(database
        .with_file_name("cross-process.db.uqa-locks")
        .exists());
}

#[test]
fn cross_process_idle_attachment_child() {
    let Ok(database) = std::env::var("UQA_CROSS_IDLE_CHILD_DB") else {
        return;
    };
    let handshake = std::path::PathBuf::from(std::env::var("UQA_CROSS_IDLE_CHILD_DIR").unwrap());
    let _engine = Engine::open(std::path::Path::new(&database)).unwrap();
    std::fs::write(handshake.join("idle-child-ready"), b"1").unwrap();
    wait_for_file(&handshake.join("release-idle-child"));
}

#[test]
fn stale_cross_process_rewrite_does_not_capture_a_reused_primary_key() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("cross-stale-rewrite.db");
    let engine = Engine::open(&database).unwrap();
    engine
        .sql(
            "CREATE TABLE recycled (id INTEGER PRIMARY KEY, value TEXT)",
            &[],
        )
        .unwrap();
    engine
        .sql("INSERT INTO recycled VALUES (1, 'old')", &[])
        .unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("queries::sql_row_locks_recheck::cross_process_idle_attachment_child")
        .arg("--nocapture")
        .env("UQA_CROSS_IDLE_CHILD_DB", &database)
        .env("UQA_CROSS_IDLE_CHILD_DIR", directory.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_file(&directory.path().join("idle-child-ready"));

    engine
        .sql("UPDATE recycled SET id = 2 WHERE id = 1", &[])
        .unwrap();
    engine
        .sql("DELETE FROM recycled WHERE id = 2", &[])
        .unwrap();
    engine
        .sql("INSERT INTO recycled VALUES (1, 'fresh')", &[])
        .unwrap();
    let result = engine
        .sql("SELECT id, value FROM recycled FOR UPDATE", &[])
        .unwrap();

    std::fs::write(directory.path().join("release-idle-child"), b"1").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].get("id"), Some(&Value::Int(1)));
    assert_eq!(
        result.rows[0].get("value"),
        Some(&Value::Str("fresh".into()))
    );
}

#[test]
fn cross_process_exit_writer_child() {
    let Ok(database) = std::env::var("UQA_CROSS_EXIT_WRITER_DB") else {
        return;
    };
    let handshake = std::path::PathBuf::from(std::env::var("UQA_CROSS_EXIT_WRITER_DIR").unwrap());
    wait_for_file(&handshake.join("reader-at-gate"));
    let engine = Engine::open(std::path::Path::new(&database)).unwrap();
    engine
        .sql("UPDATE exit_writer SET value = 'new' WHERE id = 1", &[])
        .unwrap();
    std::fs::write(handshake.join("exit-writer-done"), b"1").unwrap();
}

#[test]
fn row_lock_rechecks_a_commit_after_the_external_writer_exits() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("cross-exited-writer.db");
    let engine = Engine::open(&database).unwrap();
    engine
        .sql(
            "CREATE TABLE exit_writer (id INTEGER PRIMARY KEY, value TEXT)",
            &[],
        )
        .unwrap();
    engine
        .sql("INSERT INTO exit_writer VALUES (1, 'old')", &[])
        .unwrap();
    let handshake = directory.path().to_path_buf();
    engine
        .register_scalar_function_with_options(
            "cross_process_exit_gate",
            SQLFunctionOptions::read_only(SQLFunctionVolatility::Volatile),
            move |_args: &[Value]| {
                std::fs::write(handshake.join("reader-at-gate"), b"1").unwrap();
                wait_for_file(&handshake.join("exit-writer-done"));
                Ok(Value::Int(1))
            },
        )
        .unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("queries::sql_row_locks_recheck::cross_process_exit_writer_child")
        .arg("--nocapture")
        .env("UQA_CROSS_EXIT_WRITER_DB", &database)
        .env("UQA_CROSS_EXIT_WRITER_DIR", directory.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();

    let result = engine
        .sql(
            "SELECT id, value, cross_process_exit_gate() AS gate FROM exit_writer ORDER BY gate FOR UPDATE",
            &[],
        )
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].get("value"), Some(&Value::Str("new".into())));
}

/// Child half of the cross-process deadlock test: locks row 2, then blocks requesting row 1 while the parent holds row 1 and requests row 2.
#[test]
fn cross_process_deadlock_child() {
    let Ok(database) = std::env::var("UQA_CROSS_DEADLOCK_CHILD_DB") else {
        return;
    };
    let handshake =
        std::path::PathBuf::from(std::env::var("UQA_CROSS_DEADLOCK_CHILD_DIR").unwrap());
    let engine = Engine::open(std::path::Path::new(&database)).unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    engine
        .sql("SELECT id FROM accounts WHERE id = 2 FOR UPDATE", &[])
        .unwrap();
    std::fs::write(handshake.join("child-holds-row2"), b"1").unwrap();
    wait_for_file(&handshake.join("parent-holds-row1"));
    let outcome = engine.sql("SELECT id FROM accounts WHERE id = 1 FOR UPDATE", &[]);
    let outcome_tag = match &outcome {
        Ok(_) => "granted".to_string(),
        Err(error) => sqlstate(error),
    };
    publish_file_contents(&handshake.join("child-outcome"), outcome_tag);
    engine.sql("ROLLBACK", &[]).ok();
}

#[test]
fn separate_processes_detect_lock_cycles() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("cross-deadlock.db");
    {
        let engine = Engine::open(&database).unwrap();
        seed_accounts(&engine);
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("queries::sql_row_locks_recheck::cross_process_deadlock_child")
        .arg("--nocapture")
        .env("UQA_CROSS_DEADLOCK_CHILD_DB", &database)
        .env("UQA_CROSS_DEADLOCK_CHILD_DIR", directory.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_file(&directory.path().join("child-holds-row2"));

    let engine = Engine::open(&database).unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    engine
        .sql("SELECT id FROM accounts WHERE id = 1 FOR UPDATE", &[])
        .unwrap();
    std::fs::write(directory.path().join("parent-holds-row1"), b"1").unwrap();
    let parent_outcome = engine.sql("SELECT id FROM accounts WHERE id = 2 FOR UPDATE", &[]);
    let parent_tag = match &parent_outcome {
        Ok(_) => "granted".to_string(),
        Err(error) => sqlstate(error),
    };
    engine.sql("ROLLBACK", &[]).ok();
    let child_tag = wait_for_file_contents(&directory.path().join("child-outcome"));
    assert!(child.wait().unwrap().success());
    let mut outcomes = [parent_tag, child_tag];
    outcomes.sort_unstable();
    assert_eq!(outcomes, ["40P01", "granted"]);
}

#[test]
fn mixed_process_deadlock_child() {
    let Ok(database) = std::env::var("UQA_MIXED_DEADLOCK_CHILD_DB") else {
        return;
    };
    let handshake =
        std::path::PathBuf::from(std::env::var("UQA_MIXED_DEADLOCK_CHILD_DIR").unwrap());
    let engine = Engine::open(std::path::Path::new(&database)).unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    engine
        .sql("SELECT id FROM accounts WHERE id = 3 FOR UPDATE", &[])
        .unwrap();
    publish_file_contents(
        &handshake.join("mixed-child-holds-row3"),
        engine.backend_process_id().to_string(),
    );
    wait_for_file(&handshake.join("mixed-child-request-row1"));
    let outcome = engine.sql("SELECT id FROM accounts WHERE id = 1 FOR UPDATE", &[]);
    let outcome_tag = match &outcome {
        Ok(_) => "granted".to_string(),
        Err(error) => sqlstate(error),
    };
    publish_file_contents(&handshake.join("mixed-child-outcome"), outcome_tag);
    engine.sql("ROLLBACK", &[]).ok();
}

#[test]
fn separate_processes_detect_cycles_that_include_a_local_wait_edge() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("mixed-cross-deadlock.db");
    {
        let engine = Engine::open(&database).unwrap();
        seed_accounts(&engine);
    }
    let session_a = Engine::open(&database).unwrap();
    let session_b = session_a.new_session().unwrap();
    session_a.sql("BEGIN", &[]).unwrap();
    session_b.sql("BEGIN", &[]).unwrap();
    session_a
        .sql("SELECT id FROM accounts WHERE id = 1 FOR UPDATE", &[])
        .unwrap();
    session_b
        .sql("SELECT id FROM accounts WHERE id = 2 FOR UPDATE", &[])
        .unwrap();

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("queries::sql_row_locks_recheck::mixed_process_deadlock_child")
        .arg("--nocapture")
        .env("UQA_MIXED_DEADLOCK_CHILD_DB", &database)
        .env("UQA_MIXED_DEADLOCK_CHILD_DIR", directory.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let child_pid = wait_for_file_contents(&directory.path().join("mixed-child-holds-row3"))
        .parse::<i32>()
        .unwrap();
    let observer = session_a.new_session().unwrap();
    let waiter_pid = session_b.backend_process_id();
    let (done_tx, done_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let outcome = session_b.sql("SELECT id FROM accounts WHERE id = 3 FOR UPDATE", &[]);
        let outcome_tag = match &outcome {
            Ok(_) => "granted".to_string(),
            Err(error) => sqlstate(error),
        };
        session_b.sql("ROLLBACK", &[]).ok();
        done_tx.send(outcome_tag).unwrap();
    });
    assert!(crate::waits::blocked_by(
        &observer,
        waiter_pid,
        child_pid,
        || waiter.is_finished()
    ));
    std::fs::write(directory.path().join("mixed-child-request-row1"), b"1").unwrap();
    let outcome_path = directory.path().join("mixed-child-outcome");
    assert!(crate::waits::blocked_by(
        &observer,
        child_pid,
        session_a.backend_process_id(),
        || outcome_path.exists()
    ));

    let (session_a_tx, session_a_rx) = mpsc::channel();
    let session_a_waiter = std::thread::spawn(move || {
        let outcome = session_a.sql("SELECT id FROM accounts WHERE id = 2 FOR UPDATE", &[]);
        let outcome_tag = match &outcome {
            Ok(_) => "granted".to_string(),
            Err(error) => sqlstate(error),
        };
        session_a.sql("ROLLBACK", &[]).ok();
        session_a_tx.send(outcome_tag).unwrap();
    });
    let parent_outcome = session_a_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let waiter_outcome = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let child_outcome = wait_for_file_contents(&outcome_path);
    assert!(child.wait().unwrap().success());
    session_a_waiter.join().unwrap();
    waiter.join().unwrap();
    let mut outcomes = [parent_outcome, waiter_outcome, child_outcome];
    outcomes.sort_unstable();
    assert_eq!(outcomes, ["40P01", "granted", "granted"]);
}

#[path = "sql_row_locks_recheck/foreign_key_snapshot.rs"]
mod foreign_key_snapshot;
