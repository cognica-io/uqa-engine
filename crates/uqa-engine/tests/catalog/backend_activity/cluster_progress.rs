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
fn heap_rewrite_and_progress_catalogs_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("rewrites"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../tests/parity/pg18/cluster_progress.expected.json"),
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rewrite_progress_is_scoped_to_the_locked_relation(
    #[case] provider: usize,
    #[values(false, true)] cancel: bool,
    #[values(false, true)] cluster: bool,
) {
    use std::{sync::Arc, time::Duration};
    use uqa_core::Value;
    use uqa_sql::SQLParam;

    let directory = tempfile::tempdir().unwrap();
    let worker = Arc::new(crate::open_test_provider(
        provider,
        &directory.path().join("rewrite"),
    ));
    let owner = worker.new_session().unwrap();
    let limited = worker.new_session().unwrap();
    limited.sql("SET ROLE pg_read_all_data", &[]).unwrap();
    let (paused, release) = super::pause_next_index_key(&worker, Some(&owner));
    let pid = [SQLParam::Scalar(Value::Int(i64::from(
        worker.backend_process_id(),
    )))];
    let query = "SELECT relid='target'::regclass AS target,command,phase,cluster_index_relid,heap_tuples_scanned,heap_tuples_written,heap_blks_total,heap_blks_scanned,index_rebuild_count FROM pg_catalog.pg_stat_progress_cluster WHERE pid=$1::integer";
    let inspect = "SELECT count(*) AS rows, sum(k) AS total FROM target WHERE k BETWEEN 1 AND 64";
    let before = worker.sql(inspect, &[]).unwrap().rows;
    std::thread::scope(|scope| {
        let command = if cluster {
            "CLUSTER target USING target_pkey"
        } else {
            "VACUUM FULL target"
        };
        let run = scope.spawn(|| worker.sql(command, &[]));
        let release = release;
        paused
            .recv_timeout(Duration::from_secs(60))
            .expect("rebuilding second index");
        let visible = owner.sql(query, &pid).unwrap().rows;
        let masked = limited.sql(query, &pid).unwrap().rows;
        let ordinary = owner
            .sql(
                "SELECT pid FROM pg_stat_progress_vacuum WHERE pid=$1::integer",
                &pid,
            )
            .unwrap()
            .rows;
        if cancel {
            worker.cancellation_token().cancel();
        }
        release.send(()).unwrap();
        let result = run.join().unwrap();
        assert!(ordinary.is_empty());
        assert_eq!(visible.len(), 1);
        let row = &visible[0];
        assert_eq!(row["target"], Value::Bool(true));
        assert_eq!(
            row["command"],
            Value::Str(if cluster { "CLUSTER" } else { "VACUUM FULL" }.into())
        );
        assert_eq!(row["phase"], Value::Str("rebuilding index".into()));
        for (key, expected) in [
            ("cluster_index_relid", 0),
            ("heap_tuples_scanned", 64),
            ("heap_tuples_written", 64),
            ("heap_blks_total", 1),
            ("heap_blks_scanned", 1),
            ("index_rebuild_count", 1),
        ] {
            assert_eq!(row[key], Value::Int(expected), "{key}");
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
    assert_eq!(worker.sql(inspect, &[]).unwrap().rows, before);
    let preference = worker
        .sql(
            "SELECT indisclustered FROM pg_index WHERE indexrelid='target_pkey'::regclass",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(
        preference[0]["indisclustered"],
        Value::Bool(cluster && !cancel)
    );
    assert_eq!(
        worker
            .sql("SELECT k FROM target WHERE gated_key(k)=42", &[])
            .unwrap()
            .rows[0]["k"],
        Value::Int(42)
    );
}
