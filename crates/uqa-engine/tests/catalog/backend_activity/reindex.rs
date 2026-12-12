//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rebuilds_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("reindex"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../tests/parity/pg18/reindex_progress.expected.json"),
    );
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../tests/parity/pg18/concurrent_reindex.expected.json"),
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rebuild_keeps_the_logical_index_and_replaces_storage_only_on_commit(
    #[case] provider: usize,
    #[values(false, true)] cancel: bool,
    #[values("REINDEX INDEX target_gate", "REINDEX TABLE target")] command: &str,
) {
    use std::{sync::Arc, time::Duration};
    use uqa_core::Value;
    use uqa_sql::SQLParam;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index");
    let worker = Arc::new(crate::open_test_provider(provider, &path));
    let owner = worker.new_session().unwrap();
    let limited = worker.new_session().unwrap();
    limited.sql("SET ROLE pg_read_all_data", &[]).unwrap();
    let (paused, release) = super::pause_next_index_key(&worker, Some(&owner));
    let pid = [SQLParam::Scalar(Value::Int(i64::from(
        worker.backend_process_id(),
    )))];
    let query="SELECT relid='target'::regclass AS heap,index_relid='target_gate'::regclass AS target,command,phase,blocks_done,blocks_total,tuples_done,tuples_total,partitions_done,partitions_total FROM pg_stat_progress_create_index WHERE pid=$1::integer";
    let catalog = "SELECT oid,relfilenode FROM pg_class WHERE oid='target_gate'::regclass";
    let before = worker.sql(catalog, &[]).unwrap().rows.remove(0);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| worker.sql(command, &[]));
        let release = release;
        paused
            .recv_timeout(Duration::from_secs(60))
            .expect("index scan");
        let visible = owner.sql(query, &pid).unwrap().rows;
        let masked = limited.sql(query, &pid).unwrap().rows;
        if cancel {
            worker.cancellation_token().cancel();
        }
        release.send(()).unwrap();
        let result = run.join().unwrap();
        assert_eq!(visible.len(), 1);
        let row = &visible[0];
        assert_eq!(row["heap"], Value::Bool(true));
        assert_eq!(row["target"], Value::Bool(true));
        assert_eq!(row["command"], Value::Str("REINDEX".into()));
        assert_eq!(
            row["phase"],
            Value::Str("building index: scanning table".into())
        );
        for key in ["blocks_done", "blocks_total"] {
            assert_eq!(row[key], Value::Int(1), "{key}");
        }
        for key in [
            "tuples_done",
            "tuples_total",
            "partitions_done",
            "partitions_total",
        ] {
            assert_eq!(row[key], Value::Int(0), "{key}");
        }
        assert_eq!(masked.len(), 1);
        assert!(masked[0].values().all(|v| *v == Value::Null), "{masked:?}");
        if cancel {
            let error = result.unwrap_err();
            assert_eq!(error.sqlstate(), Some("57014"), "{error}");
            worker.reset_cancellation();
        } else {
            result.unwrap();
        }
    });
    assert!(owner.sql(query, &pid).unwrap().rows.is_empty());
    let after = worker.sql(catalog, &[]).unwrap().rows.remove(0);
    assert_eq!(after["oid"], before["oid"]);
    assert_eq!(after["relfilenode"] == before["relfilenode"], cancel);
    assert_eq!(
        worker
            .sql("SELECT k FROM target WHERE gated_key(k)=42", &[])
            .unwrap()
            .rows[0]["k"],
        Value::Int(42)
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn concurrent_build_interlocks_with_writers_and_retains_the_committed_state(
    #[case] provider: usize,
    #[values(false, true)] reindex: bool,
    #[values(false, true)] cancel: bool,
) {
    use uqa_core::Value;
    use uqa_sql::SQLParam;
    let directory = tempfile::tempdir().unwrap();
    let worker = crate::open_test_provider(provider, &directory.path().join("build"));
    let writer = worker.new_session().unwrap();
    let observer = worker.new_session().unwrap();
    let (paused, release) = super::pause_next_index_key(&worker, reindex.then_some(&observer));
    let params = [SQLParam::Scalar(Value::Int(i64::from(
        worker.backend_process_id(),
    )))];
    let (sql, command, pending) = if reindex {
        (
            "REINDEX INDEX CONCURRENTLY target_gate",
            "REINDEX CONCURRENTLY",
            "target_gate_ccnew",
        )
    } else {
        (
            "CREATE INDEX CONCURRENTLY target_gate ON target(gated_key(k))",
            "CREATE INDEX CONCURRENTLY",
            "target_gate",
        )
    };
    let query="SELECT command, phase, lockers_total, lockers_done, current_locker_pid, blocks_total, blocks_done, index_relid::regclass::text AS name FROM pg_stat_progress_create_index WHERE pid=$1::integer";
    let catalog="SELECT c.relname AS name, i.indisvalid, i.indisready, i.indislive FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid WHERE i.indrelid='target'::regclass AND NOT i.indisprimary ORDER BY c.relname";
    writer
        .sql(
            "SET lock_timeout='5s'; BEGIN; LOCK TABLE target IN ROW EXCLUSIVE MODE",
            &[],
        )
        .unwrap();
    let wait = crate::waits::LockWait::between(&observer, &worker, &writer);
    let token = worker.cancellation_token();
    let handle = std::thread::spawn(move || worker.sql(sql, &[]));
    let blocked = wait.observed(&handle);
    let initial = observer.sql(query, &params);
    let declared = observer.sql(catalog, &[]);
    writer.sql("COMMIT", &[]).unwrap();
    let scanned = paused.recv_timeout(crate::waits::COMPLETION);
    let scanning = observer.sql(query, &params);
    let written = if cancel {
        token.cancel();
        None
    } else {
        Some(writer.sql("INSERT INTO target VALUES (65); UPDATE target SET k=66 WHERE k=3; DELETE FROM target WHERE k=4",&[]))
    };
    let _ = release.send(());
    let result = handle.join().unwrap();
    if cancel {
        assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
    } else {
        result.unwrap();
    }
    if let Some(written) = written {
        written.unwrap();
    }
    scanned.unwrap();
    assert!(blocked);
    let initial = initial.unwrap().rows.remove(0);
    assert_eq!(initial["command"], Value::Str(command.into()));
    assert_eq!(
        initial["phase"],
        Value::Str("waiting for writers before build".into())
    );
    assert_eq!(initial["lockers_total"], Value::Int(1));
    assert_eq!(initial["lockers_done"], Value::Int(0));
    assert_eq!(
        initial["current_locker_pid"],
        Value::Int(i64::from(writer.backend_process_id()))
    );
    assert_eq!(initial["name"], Value::Str("target_gate".into()));
    let declared = declared.unwrap().rows;
    let building = declared.last().unwrap();
    assert_eq!(building["name"], Value::Str(pending.into()));
    assert_eq!(building["indisready"], Value::Bool(false));
    assert_eq!(building["indisvalid"], Value::Bool(false));
    assert_eq!(building["indislive"], Value::Bool(true));
    let scan = scanning.unwrap().rows.remove(0);
    assert_eq!(
        scan["phase"],
        Value::Str("building index: scanning table".into())
    );
    assert_eq!(scan["name"], Value::Str(pending.into()));
    assert_eq!(scan["blocks_done"], Value::Int(1));
    assert_eq!(scan["blocks_total"], Value::Int(1));
    assert_eq!(scan["lockers_total"], Value::Int(0));
    assert!(observer.sql(query, &params).unwrap().rows.is_empty());
    let final_state = observer.sql(catalog, &[]).unwrap().rows;
    if cancel {
        assert_eq!(final_state, declared);
    } else {
        assert_eq!(final_state.len(), 1);
        assert_eq!(final_state[0]["indisvalid"], Value::Bool(true));
        assert_eq!(final_state[0]["indisready"], Value::Bool(true));
        assert_eq!(final_state[0]["name"], Value::Str("target_gate".into()));
        for k in [3, 4, 65, 66] {
            let rows = observer
                .sql(
                    "SELECT k FROM target WHERE gated_key(k)=$1::integer",
                    &[SQLParam::Scalar(Value::Int(k))],
                )
                .unwrap()
                .rows;
            assert_eq!(rows.len(), usize::from(k >= 65));
        }
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn concurrent_validation_waits_for_writers_then_older_snapshots(
    #[case] provider: usize,
    #[values(false, true)] second_snapshot: bool,
) {
    use uqa_core::Value;
    use uqa_sql::SQLParam;
    let directory = tempfile::tempdir().unwrap();
    let worker = crate::open_test_provider(provider, &directory.path().join("validation"));
    let reader = worker.new_session().unwrap();
    let observer = worker.new_session().unwrap();
    let writer = worker.new_session().unwrap();
    let (paused, release) = super::pause_next_index_key(&worker, None);
    let pid = worker.backend_process_id();
    let params = [SQLParam::Scalar(Value::Int(i64::from(pid)))];
    let token = worker.cancellation_token();
    let query="SELECT phase,lockers_total,lockers_done,current_locker_pid,tuples_total,tuples_done,blocks_total,blocks_done FROM pg_stat_progress_create_index WHERE pid=$1::integer";
    let state="SELECT indisready,indisvalid,indislive FROM pg_index WHERE indexrelid='target_gate'::regclass";
    reader
        .sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM target",
            &[],
        )
        .unwrap();
    let handle = std::thread::spawn(move || {
        worker.sql(
            "CREATE INDEX CONCURRENTLY target_gate ON target(gated_key(k))",
            &[],
        )
    });
    paused.recv_timeout(crate::waits::COMPLETION).unwrap();
    writer
        .sql("BEGIN;LOCK TABLE target IN ROW EXCLUSIVE MODE", &[])
        .unwrap();
    release.send(()).unwrap();
    let writer_wait = crate::waits::blocked_by(&observer, pid, writer.backend_process_id(), || {
        handle.is_finished()
    });
    let first = observer.sql(query, &params);
    let ready = observer.sql(state, &[]);
    if second_snapshot {
        observer
            .sql(
                "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM target",
                &[],
            )
            .unwrap();
    }
    writer.sql("COMMIT", &[]).unwrap();
    // Poll on the existing reader. A fresh transaction can itself be sampled as an old snapshot.
    let snapshot_wait = crate::waits::blocked_by(&reader, pid, reader.backend_process_id(), || {
        handle.is_finished()
    });
    let second = observer.sql(query, &params);
    token.cancel();
    if second_snapshot {
        observer.sql("COMMIT", &[]).unwrap();
    }
    reader.sql("COMMIT", &[]).unwrap();
    let result = handle.join().unwrap();
    assert!(writer_wait);
    assert!(snapshot_wait, "{second:?}");
    assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
    let first = &first.unwrap().rows[0];
    let second = &second.unwrap().rows[0];
    for (row, phase, blocker, expected) in [
        (first, "waiting for writers before validation", &writer, 1),
        (
            second,
            "waiting for old snapshots",
            &reader,
            1 + i64::from(second_snapshot),
        ),
    ] {
        assert_eq!(row["phase"], Value::Str(phase.into()));
        assert_eq!(row["lockers_total"], Value::Int(expected));
        assert_eq!(row["lockers_done"], Value::Int(0));
        assert_eq!(
            row["current_locker_pid"],
            Value::Int(i64::from(blocker.backend_process_id()))
        );
    }
    for key in ["tuples_total", "tuples_done"] {
        assert_eq!(first[key], Value::Int(64));
        assert_eq!(second[key], Value::Int(0));
    }
    assert_eq!(second["blocks_total"], Value::Int(1));
    assert_eq!(second["blocks_done"], Value::Int(0));
    let pending = ready.unwrap().rows.remove(0);
    assert_eq!(pending["indisready"], Value::Bool(true));
    assert_eq!(pending["indisvalid"], Value::Bool(false));
    assert_eq!(pending["indislive"], Value::Bool(true));
    assert!(observer.sql(query, &params).unwrap().rows.is_empty());
    assert_eq!(observer.sql(state, &[]).unwrap().rows[0], pending);
    observer
        .sql("REINDEX INDEX CONCURRENTLY target_gate", &[])
        .unwrap();
    assert_eq!(
        observer.sql(state, &[]).unwrap().rows[0]["indisvalid"],
        Value::Bool(true)
    );
}
