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
