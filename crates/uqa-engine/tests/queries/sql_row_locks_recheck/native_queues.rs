//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` relation wait order across independent SQL processes.

use super::{
    publish_file_contents, spawn_cross_process_child, sqlstate, wait_for_file_contents, Engine,
};
use std::path::Path;

#[test]
#[ignore = "subprocess entry point for the cross-process relation queue schedule"]
fn exclusive_waiter_child() {
    let Ok(path) = std::env::var("UQA_CROSS_LOCK_CHILD_DB") else {
        return;
    };
    let directory = std::env::var_os("UQA_CROSS_LOCK_CHILD_DIR").unwrap();
    let directory = Path::new(&directory);
    let engine = Engine::open(Path::new(&path)).unwrap();
    engine.sql("SET lock_timeout = '30s'", &[]).unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    publish_file_contents(
        &directory.join("exclusive-pid"),
        engine.backend_process_id().to_string(),
    );
    let result = engine.sql("LOCK TABLE lock_alpha IN ACCESS EXCLUSIVE MODE", &[]);
    let outcome = result.map_or_else(|error| sqlstate(&error), |_| "granted".to_owned());
    engine.sql("ROLLBACK", &[]).unwrap();
    publish_file_contents(&directory.join("exclusive-outcome"), outcome);
}

#[test]
fn wait_order_across_processes_rejects_a_late_nowait_reader_and_resolves_a_soft_cycle() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("queue.db");
    let observer = Engine::open(&database).unwrap();
    observer
        .sql("CREATE TABLE lock_alpha (id integer)", &[])
        .unwrap();
    observer
        .sql("CREATE TABLE lock_beta (id integer)", &[])
        .unwrap();
    let owner = observer.new_session().unwrap();
    let reader = observer.new_session().unwrap();
    for session in [&owner, &reader] {
        session.sql("SET lock_timeout = '30s'", &[]).unwrap();
        session.sql("BEGIN", &[]).unwrap();
    }
    owner
        .sql("LOCK TABLE lock_alpha IN ACCESS SHARE MODE", &[])
        .unwrap();
    reader
        .sql("LOCK TABLE lock_beta IN ACCESS EXCLUSIVE MODE", &[])
        .unwrap();
    let mut child = spawn_cross_process_child(
        "queries::sql_row_locks_recheck::native_queues::exclusive_waiter_child",
        &database,
        directory.path(),
    );
    let exclusive = wait_for_file_contents(&directory.path().join("exclusive-pid"))
        .parse::<i32>()
        .unwrap();
    let outcome = directory.path().join("exclusive-outcome");
    let held = crate::waits::blocked_by(&observer, exclusive, owner.backend_process_id(), || {
        outcome.exists()
    });

    let probe = observer.new_session().unwrap();
    probe.sql("BEGIN; SAVEPOINT before_lock", &[]).unwrap();
    let conditional = probe
        .sql("LOCK TABLE lock_alpha IN ACCESS SHARE MODE NOWAIT", &[])
        .map(|_| ())
        .map_err(|error| sqlstate(&error));
    probe
        .sql(
            "ROLLBACK TO before_lock; SET LOCAL lock_timeout = '50ms'",
            &[],
        )
        .unwrap();
    let timeout = probe
        .sql("LOCK TABLE lock_alpha IN ACCESS SHARE MODE", &[])
        .unwrap_err();
    let blockers = observer
        .sql(
            "SELECT cardinality(pg_blocking_pids($1::integer)) AS remaining",
            &[uqa_sql::SQLParam::Scalar(uqa_core::Value::Int(i64::from(
                probe.backend_process_id(),
            )))],
        )
        .unwrap();
    probe.sql("ROLLBACK TO before_lock; COMMIT", &[]).unwrap();
    let upgrade = owner.sql("LOCK TABLE lock_alpha IN ROW SHARE MODE NOWAIT", &[]);
    let reader_pid = reader.backend_process_id();
    let worker = std::thread::spawn(move || {
        let acquired = reader.sql("LOCK TABLE lock_alpha IN ACCESS SHARE MODE", &[]);
        reader.sql("ROLLBACK", &[]).unwrap();
        acquired
    });
    let queued =
        crate::waits::blocked_by(&observer, reader_pid, exclusive, || worker.is_finished());

    // The owner needs the reader's second relation. Moving the compatible reader ahead of the exclusive waiter is the only order that lets all three finish.
    let owner_result = owner.sql("LOCK TABLE lock_beta IN ACCESS SHARE MODE", &[]);
    owner.sql("ROLLBACK", &[]).unwrap();
    let reader_result = worker.join().unwrap();
    assert!(child.wait().unwrap().success());
    assert!(held, "the exclusive waiter must report its granted blocker");
    assert_eq!(conditional, Err("55P03".to_owned()));
    assert_eq!(sqlstate(&timeout), "55P03");
    assert!(timeout.to_string().contains("lock timeout"), "{timeout}");
    assert_eq!(blockers.rows[0]["remaining"], uqa_core::Value::Int(0));
    upgrade.unwrap();
    assert!(
        queued,
        "the later reader must report the earlier exclusive waiter"
    );
    owner_result.unwrap();
    reader_result.unwrap();
    assert_eq!(wait_for_file_contents(&outcome), "granted");
}
