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
fn index_progress_catalog_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("index_build"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../tests/parity/pg18/create_index_progress.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn index_expression_observes_its_own_heap_scan(#[case] provider: usize) {
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("build"));
    db.sql("CREATE TABLE indexed(k integer);
        INSERT INTO indexed VALUES (1),(2);
        CREATE FUNCTION current_index_key(i integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT AS $$
        DECLARE report record;
        BEGIN
            PERFORM pg_catalog.pg_stat_clear_snapshot();
            SELECT command,phase,relid,index_relid,blocks_total,blocks_done,tuples_total,tuples_done
              INTO report FROM pg_catalog.pg_stat_progress_create_index WHERE pid=pg_backend_pid();
            RAISE NOTICE '%|%|%|%|%|%|%|%',report.command,report.phase,report.relid='public.indexed'::regclass,
              report.index_relid,report.blocks_total,report.blocks_done,report.tuples_total,report.tuples_done;
            RETURN i;
        END $$", &[]).unwrap();
    db.sql(
        "CREATE INDEX expression_build ON indexed(current_index_key(k))",
        &[],
    )
    .unwrap();
    let notices = db.take_sql_notices();
    assert!(
        notices
            .iter()
            .any(|n| n.message == "CREATE INDEX|building index: scanning table|t|0|1|1|0|0"),
        "{notices:?}"
    );
    let idle = || {
        db.sql("SELECT count(*) AS n FROM pg_catalog.pg_stat_progress_create_index WHERE pid=pg_backend_pid()", &[]).unwrap().rows[0]["n"].clone()
    };
    assert_eq!(idle(), Value::Int(0));
    db.sql("INSERT INTO indexed VALUES (1)", &[]).unwrap();
    let error = db
        .sql(
            "CREATE UNIQUE INDEX duplicate_key ON indexed(current_index_key(k))",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("23505"), "{error}");
    assert_eq!(idle(), Value::Int(0));
    db.sql(
        "SET track_activities=off; CREATE INDEX untracked_build ON indexed((k+1))",
        &[],
    )
    .unwrap();
    assert_eq!(idle(), Value::Int(0));
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn independent_session_reads_a_paused_index_build(
    #[case] provider: usize,
    #[values(false, true)] cancel: bool,
) {
    use std::{
        sync::{mpsc, Arc, Mutex},
        time::Duration,
    };
    use uqa_core::Value;
    use uqa_engine::{SQLFunctionOptions, SQLFunctionVolatility};
    use uqa_sql::SQLParam;

    let directory = tempfile::tempdir().unwrap();
    let worker = Arc::new(crate::open_test_provider(
        provider,
        &directory.path().join("build"),
    ));
    let owner = worker.new_session().unwrap();
    let limited = worker.new_session().unwrap();
    limited.sql("SET ROLE pg_read_all_data", &[]).unwrap();
    let (entered, paused) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let resume = Mutex::new(Some(resume));
    worker
        .register_scalar_function_with_options(
            "pause_index_row",
            SQLFunctionOptions::read_only(SQLFunctionVolatility::Immutable),
            move |args: &[Value]| {
                if let Some(resume) = resume.lock().unwrap().take() {
                    let _ = entered.send(());
                    let _ = resume.recv();
                }
                Ok(args[0].clone())
            },
        )
        .unwrap();
    worker
        .sql(
            "CREATE TABLE target(k integer);
        INSERT INTO target SELECT i FROM generate_series(1,64) AS g(i);
        CREATE FUNCTION gated_key(i integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE AS $$
        BEGIN PERFORM pause_index_row(i); RETURN i; END $$",
            &[],
        )
        .unwrap();
    let pid = [SQLParam::Scalar(Value::Int(i64::from(
        worker.backend_process_id(),
    )))];
    let query = "SELECT relid='target'::regclass AS target,index_relid,command,phase,blocks_total,blocks_done,tuples_total,tuples_done
        FROM pg_catalog.pg_stat_progress_create_index WHERE pid=$1::integer";
    std::thread::scope(|scope| {
        let run =
            scope.spawn(|| worker.sql("CREATE INDEX target_gate ON target(gated_key(k))", &[]));
        // Drop the sender before joining if the SQL observation fails.
        let release = release;
        paused
            .recv_timeout(Duration::from_secs(60))
            .expect("index key evaluated");
        let visible = owner.sql(query, &pid).unwrap().rows;
        let masked = limited.sql(query, &pid).unwrap().rows;
        if cancel {
            worker.cancellation_token().cancel();
        }
        release.send(()).unwrap();
        let result = run.join().unwrap();
        assert_eq!(visible.len(), 1);
        let row = &visible[0];
        assert_eq!(row["target"], Value::Bool(true));
        assert_eq!(row["command"], Value::Str("CREATE INDEX".into()));
        assert_eq!(
            row["phase"],
            Value::Str("building index: scanning table".into())
        );
        for (key, expected) in [
            ("index_relid", 0),
            ("blocks_total", 1),
            ("blocks_done", 1),
            ("tuples_total", 0),
            ("tuples_done", 0),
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
}
