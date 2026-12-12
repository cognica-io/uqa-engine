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
    let storage = crate::persistent_test_provider(provider, &directory.path().join("build"));
    let worker = uqa_engine::Engine::from_persistent_provider(storage.clone()).unwrap();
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
        assert_published_keys(&observer, storage.as_ref());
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

// An expression predicate may use a heap scan. Check the physical key of the published index independently.
fn assert_published_keys(
    db: &uqa_engine::Engine,
    storage: &dyn uqa_storage::PersistentStorageProvider,
) {
    use uqa_core::Value;
    let row = db.catalog_index("target_gate").unwrap().unwrap();
    let selected = uqa_execution::catalog::index::index_definition(&row)
        .unwrap()
        .catalog
        .unwrap();
    let field = uqa_storage::ValueIndexKey::Index(selected.physical_key);
    let mut keys = Vec::new();
    let session = storage.open_session().unwrap();
    let built = session
        .backend
        .visit_btree_index_entries(&row.table_name, &field, &mut |_, key| {
            let Value::Row(values) = key else {
                panic!("expected an expression key, got {key:?}")
            };
            let [Value::Int(k)] = values.as_ref() else {
                panic!("expected one integer, got {values:?}")
            };
            keys.push(*k);
            Ok(())
        })
        .unwrap();
    assert!(built);
    keys.sort_unstable();
    assert_eq!(
        keys,
        (1..=66).filter(|k| !matches!(k, 3 | 4)).collect::<Vec<_>>()
    );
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

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn verbose_concurrent_replacement_reserves_each_truncated_name(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("batch"));
    let prefix = "a".repeat(60);
    let first = format!("{prefix}_i");
    let second = format!("{prefix}_j");
    db.sql(
        &format!(
            "CREATE TABLE batch(i int, j int); INSERT INTO batch VALUES (1,2);
        CREATE INDEX {first} ON batch(i); CREATE INDEX {second} ON batch(j)"
        ),
        &[],
    )
    .unwrap();
    assert!(db.take_sql_notices().is_empty());
    db.sql("REINDEX (VERBOSE) TABLE CONCURRENTLY batch", &[])
        .unwrap();
    let notices = db.take_sql_notices();
    assert_eq!(notices.len(), 3);
    assert_eq!(
        notices[0].message,
        format!(r#"index "public.{first}" was reindexed"#)
    );
    assert_eq!(
        notices[1].message,
        format!(r#"index "public.{second}" was reindexed"#)
    );
    assert!(notices[..2].iter().all(|notice| notice.detail.is_none()));
    assert_eq!(notices[2].message, r#"table "public.batch" was reindexed"#);
    #[cfg(not(target_family = "wasm"))]
    assert!(notices[2]
        .detail
        .as_deref()
        .unwrap()
        .starts_with("CPU: user: "));
    assert_eq!(
        db.sql(
            "SELECT indexrelid FROM pg_index WHERE indrelid='batch'::regclass",
            &[]
        )
        .unwrap()
        .rows
        .len(),
        2
    );
    db.sql(
        &format!("REINDEX (VERBOSE) INDEX CONCURRENTLY {second}"),
        &[],
    )
    .unwrap();
    let completed = db.take_sql_notices();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].message, notices[1].message);
    db.sql("REINDEX TABLE CONCURRENTLY batch", &[]).unwrap();
    assert!(db.take_sql_notices().is_empty());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn a_single_field_writer_prevents_staging_any_replacement_in_the_batch(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("vectors"));
    db.sql(
        "CREATE TABLE vectors (id int PRIMARY KEY, value vector(2));
        INSERT INTO vectors VALUES (1,ARRAY[1.0,0.0]),(2,ARRAY[0.0,1.0]);
        CREATE INDEX vector_value ON vectors USING hnsw(value)",
        &[],
    )
    .unwrap();
    let catalog = || {
        db.sql(
            "SELECT c.oid, c.relname, c.relfilenode, i.indisvalid, i.indisready FROM pg_index i
        JOIN pg_class c ON c.oid=i.indexrelid WHERE i.indrelid='vectors'::regclass ORDER BY c.oid",
            &[],
        )
        .unwrap()
        .rows
    };
    let before = catalog();
    assert_eq!(before.len(), 2);
    for command in [
        "REINDEX INDEX CONCURRENTLY vector_value",
        "REINDEX TABLE CONCURRENTLY vectors",
    ] {
        let error = db.sql(command, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{error}");
        assert_eq!(catalog(), before);
    }
    db.sql("REINDEX INDEX vector_value", &[]).unwrap();
    assert_ne!(catalog(), before);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn concurrent_rebuilds_follow_the_owning_temporal_constraint(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("periods"));
    db.sql(
        "CREATE TABLE periods (region daterange, during daterange, label int,
            PRIMARY KEY (region, during WITHOUT OVERLAPS));
         CREATE INDEX ordinary_index ON periods(label)",
        &[],
    )
    .unwrap();
    let indexes = || {
        db.sql(
            "SELECT i.indexrelid, i.indisexclusion, c.relfilenode
           FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
          WHERE i.indrelid='periods'::regclass ORDER BY i.indisprimary DESC",
            &[],
        )
        .unwrap()
        .rows
    };
    let before = indexes();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0]["indisexclusion"], Value::Bool(true));
    assert_eq!(before[1]["indisexclusion"], Value::Bool(false));
    let _ = db.take_sql_notices();
    db.sql("REINDEX TABLE CONCURRENTLY periods", &[]).unwrap();
    let notices = db.take_sql_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].sqlstate, "0A000");
    assert_eq!(
        notices[0].message,
        r#"cannot reindex exclusion constraint index "public.periods_pkey" concurrently, skipping"#
    );
    let replaced = indexes();
    assert_eq!(before[0], replaced[0]);
    assert_ne!(before[1]["indexrelid"], replaced[1]["indexrelid"]);
    let error = db
        .sql("REINDEX INDEX CONCURRENTLY periods_pkey", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert_eq!(
        error.to_string(),
        "concurrent index creation for exclusion constraints is not supported"
    );
    assert_eq!(indexes(), replaced);
    db.sql("REINDEX INDEX periods_pkey", &[]).unwrap();
    let ordinary = indexes();
    assert_eq!(ordinary[0]["indexrelid"], before[0]["indexrelid"]);
    assert_ne!(ordinary[0]["relfilenode"], before[0]["relfilenode"]);
    assert_eq!(ordinary[0]["indisexclusion"], Value::Bool(true));
    assert_eq!(ordinary[1], replaced[1]);
}
