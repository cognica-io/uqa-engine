//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::{ClientConnection, ClientPeer, GSSAPIConnection, SSLConnection};
use uqa_sql::SQLParam;

#[path = "backend_activity/cross_process.rs"]
mod cross_process;
pub(super) use cross_process::wait_for_event;

#[path = "backend_activity/analyze_progress.rs"]
mod analyze_progress;
#[path = "backend_activity/base_backup_progress.rs"]
mod base_backup_progress;
#[path = "backend_activity/cluster_progress.rs"]
mod cluster_progress;
#[path = "backend_activity/create_index_progress.rs"]
mod create_index_progress;
#[path = "backend_activity/reindex.rs"]
mod reindex;
#[path = "backend_activity/vacuum_progress.rs"]
mod vacuum_progress;

fn pause_next_index_key(
    worker: &uqa_engine::Engine,
    sampler: Option<&uqa_engine::Engine>,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    use std::sync::{mpsc, Arc, Mutex};
    use uqa_engine::{SQLFunctionOptions, SQLFunctionVolatility};
    let (entered, paused) = mpsc::channel();
    let (report, observation) = mpsc::sync_channel(1);
    let observer = sampler.map(|db| Value::Int(i64::from(db.backend_process_id())));
    let receiver = Arc::new(Mutex::new(None::<mpsc::Receiver<()>>));
    let resume = Arc::clone(&receiver);
    let pid = Value::Int(i64::from(worker.backend_process_id()));
    worker
        .register_scalar_function_with_options(
            "pause_index_row",
            SQLFunctionOptions::read_only(SQLFunctionVolatility::Immutable),
            move |args: &[Value]| {
                // The statistics worker shares the function registry and can sample the same expression.
                if args[1] == pid {
                    let armed = resume.lock().unwrap().take();
                    if let Some(resume) = armed {
                        let _ = entered.send(());
                        resume
                            .recv_timeout(std::time::Duration::from_secs(60))
                            .expect("release index build");
                    }
                } else if observer.as_ref() == Some(&args[1]) {
                    let _ = report.try_send(());
                }
                Ok(args[0].clone())
            },
        )
        .unwrap();
    worker
        .sql(
            "CREATE TABLE target(k integer PRIMARY KEY);
        INSERT INTO target SELECT i FROM generate_series(1,64) AS g(i);
        CREATE FUNCTION gated_key(i integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE AS $$
        BEGIN PERFORM pause_index_row(i,pg_backend_pid()); RETURN i; END $$",
            &[],
        )
        .unwrap();
    if sampler.is_some() {
        worker
            .sql("CREATE INDEX target_gate ON target(gated_key(k))", &[])
            .unwrap();
    }
    let (release, resume) = mpsc::channel();
    *receiver.lock().unwrap() = Some(resume);
    if let Some(sampler) = sampler {
        sampler.sql("ANALYZE target", &[]).unwrap();
        observation
            .try_recv()
            .expect("statistics sampled the same index expression in another backend");
    }
    (paused, release)
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn backend_activity_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("activity"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/backend_activity.expected.json"),
    );
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/backend_activity_snapshot.expected.json"),
    );
    let own = engine.sql(
        "SELECT backend_xid IS NULL AS unassigned, backend_xmin IS NOT NULL AS reading FROM pg_stat_activity WHERE pid=pg_backend_pid()",
        &[],
    ).unwrap();
    assert_eq!(own.rows[0]["unassigned"], Value::Bool(true));
    assert_eq!(own.rows[0]["reading"], Value::Bool(true));
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn snapshot_horizons_follow_statements_transactions_and_cursors(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &directory.path().join("horizon"));
    let peer = observer.new_session().unwrap();
    let writer = observer.new_session().unwrap();
    let pid = [SQLParam::Scalar(Value::Int(i64::from(
        peer.backend_process_id(),
    )))];
    let status = || {
        let result = observer
            .sql(
                "SELECT backend_xid,backend_xmin FROM pg_stat_activity WHERE pid=$1::integer",
                &pid,
            )
            .unwrap();
        assert_eq!(result.rows[0]["backend_xid"], Value::Null);
        result.rows[0]["backend_xmin"].clone()
    };
    writer
        .sql("CREATE TEMP TABLE horizon_writer (id integer); BEGIN", &[])
        .unwrap();
    let write = |id| {
        let result = writer
            .sql(
                "INSERT INTO horizon_writer VALUES ($1::integer) RETURNING xmin",
                &[SQLParam::Scalar(Value::Int(id))],
            )
            .unwrap();
        let xid = result.rows[0]["xmin"].clone();
        assert!(matches!(xid, Value::Int(_)));
        xid
    };
    let oldest = write(1);
    for (isolation, fixed) in [
        ("READ COMMITTED", false),
        ("REPEATABLE READ", true),
        ("SERIALIZABLE", true),
    ] {
        peer.sql(&format!("BEGIN ISOLATION LEVEL {isolation}"), &[])
            .unwrap();
        assert_eq!(status(), Value::Null, "{isolation} before first query");
        let active = peer
            .sql(
                "SELECT backend_xmin FROM pg_stat_activity WHERE pid=pg_backend_pid()",
                &[],
            )
            .unwrap();
        assert_eq!(active.rows[0]["backend_xmin"], oldest, "{isolation} active");
        assert_eq!(
            status(),
            if fixed { oldest.clone() } else { Value::Null },
            "{isolation} idle"
        );
        peer.sql("COMMIT", &[]).unwrap();
        assert_eq!(status(), Value::Null);
    }
    peer.sql("BEGIN; DECLARE oldest_cursor CURSOR FOR SELECT 1", &[])
        .unwrap();
    assert_eq!(status(), oldest);
    writer.sql("COMMIT; BEGIN", &[]).unwrap();
    let second = write(2);
    assert_ne!(second, oldest);
    peer.sql("DECLARE younger_cursor CURSOR FOR SELECT 2", &[])
        .unwrap();
    assert_eq!(status(), oldest);
    peer.sql("CLOSE oldest_cursor", &[]).unwrap();
    assert_eq!(status(), second);
    peer.sql(
        "SAVEPOINT hold; DECLARE dropped_cursor CURSOR FOR SELECT 3; ROLLBACK TO hold",
        &[],
    )
    .unwrap();
    assert_eq!(status(), second);
    peer.sql("CLOSE younger_cursor", &[]).unwrap();
    assert_eq!(status(), Value::Null);
    peer.sql("DECLARE held_cursor CURSOR WITH HOLD FOR SELECT 1", &[])
        .unwrap();
    assert_eq!(status(), second);
    peer.sql("COMMIT", &[]).unwrap();
    assert_eq!(status(), Value::Null);
    peer.sql("CLOSE held_cursor; BEGIN ISOLATION LEVEL REPEATABLE READ; SAVEPOINT earlier; SELECT 1; ROLLBACK TO earlier", &[]).unwrap();
    assert_eq!(status(), second);
    writer.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(status(), second);
    peer.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(status(), Value::Null);
}

fn client_transport() -> ClientConnection {
    ClientConnection {
        peer: ClientPeer::TCP {
            peer: "[2001:db8::7]:4242".parse().unwrap(),
            hostname: Some("client.example".into()),
        },
        ssl: Some(SSLConnection {
            version: "TLSv1.3".into(),
            cipher: "TLS_AES_256_GCM_SHA384".into(),
            bits: 256,
            client_dn: Some("CN=reporter".into()),
            client_serial: Some(uqa_core::DecimalValue::parse("123456789012345678901").unwrap()),
            issuer_dn: Some("CN=issuer".into()),
        }),
        gssapi: GSSAPIConnection {
            authenticated: true,
            principal: Some("reporter@EXAMPLE".into()),
            encrypted: false,
            credentials_delegated: true,
        },
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn observing_a_second_login_tracks_its_transaction_and_transport(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &directory.path().join("activity"));
    observer
        .sql("CREATE ROLE reporter LOGIN; CREATE ROLE reader", &[])
        .unwrap();
    let peer = observer
        .new_session_for_connection("reporter", client_transport())
        .unwrap();
    let pid = [SQLParam::Scalar(Value::Int(i64::from(
        peer.backend_process_id(),
    )))];
    let activity = "SELECT usename,state,wait_event_type,wait_event,query,xact_start IS NOT NULL AS in_xact,client_addr::text AS addr,client_hostname,client_port FROM pg_catalog.pg_stat_activity WHERE pid=$1::integer";
    let ssl = "SELECT ssl,version,cipher,bits,client_dn,client_serial::text AS serial,issuer_dn FROM pg_catalog.pg_stat_ssl WHERE pid=$1::integer";
    let gss = "SELECT gss_authenticated,principal,encrypted,credentials_delegated FROM pg_catalog.pg_stat_gssapi WHERE pid=$1::integer";
    let status = || observer.sql(activity, &pid).unwrap().rows.remove(0);
    let login = status();
    assert_eq!(login["usename"], Value::Str("reporter".into()));
    assert_eq!(login["state"], Value::Str("idle".into()));
    assert_eq!(login["wait_event_type"], Value::Str("Client".into()));
    assert_eq!(login["wait_event"], Value::Str("ClientRead".into()));
    assert_eq!(login["addr"], Value::Str("2001:db8::7/128".into()));
    assert_eq!(
        login["client_hostname"],
        Value::Str("client.example".into())
    );
    assert_eq!(login["client_port"], Value::Int(4242));
    let transport = observer.sql(ssl, &pid).unwrap();
    let transport = &transport.rows[0];
    for (column, expected) in [
        ("version", "TLSv1.3"),
        ("cipher", "TLS_AES_256_GCM_SHA384"),
        ("client_dn", "CN=reporter"),
        ("serial", "123456789012345678901"),
        ("issuer_dn", "CN=issuer"),
    ] {
        assert_eq!(transport[column], Value::Str(expected.into()));
    }
    assert_eq!(transport["bits"], Value::Int(256));
    assert_eq!(transport["ssl"], Value::Bool(true));
    let transport = observer.sql(gss, &pid).unwrap();
    let transport = &transport.rows[0];
    assert_eq!(transport["gss_authenticated"], Value::Bool(true));
    assert_eq!(
        transport["principal"],
        Value::Str("reporter@EXAMPLE".into())
    );
    assert_eq!(transport["encrypted"], Value::Bool(false));
    assert_eq!(transport["credentials_delegated"], Value::Bool(true));

    peer.sql("BEGIN", &[]).unwrap();
    let query = format!("SELECT 1 /*{}*/", "한".repeat(400));
    peer.sql(&query, &[]).unwrap();
    let row = status();
    assert_eq!(row["in_xact"], Value::Bool(true));
    assert_eq!(row["state"], Value::Str("idle in transaction".into()));
    let Value::Str(last_query) = &row["query"] else {
        panic!("missing peer query")
    };
    let limit = observer
        .sql(
            "SELECT setting::integer AS bytes FROM pg_catalog.pg_settings WHERE name='track_activity_query_size' AND unit='B'",
            &[],
        )
        .unwrap();
    let Value::Int(buffer_bytes) = limit.rows[0]["bytes"] else {
        panic!("missing buffer size")
    };
    let limit = usize::try_from(buffer_bytes).unwrap() - 1;
    assert!(query.starts_with(last_query));
    assert!(last_query.len() <= limit && limit - last_query.len() < "한".len());
    observer.sql("BEGIN", &[]).unwrap();
    assert_eq!(status()["query"], row["query"]);
    observer.sql("SET ROLE reader", &[]).unwrap();
    let masked = status();
    assert_eq!(masked["usename"], Value::Str("reporter".into()));
    assert_eq!(masked["state"], Value::Null);
    assert_eq!(masked["addr"], Value::Null);
    assert_eq!(
        masked["query"],
        Value::Str("<insufficient privilege>".into())
    );
    for sql in [ssl, gss] {
        assert!(observer.sql(sql, &pid).unwrap().rows.is_empty());
    }
    observer
        .sql(
            "RESET ROLE; GRANT pg_read_all_stats TO reader; SET ROLE reader",
            &[],
        )
        .unwrap();
    assert_eq!(status()["query"], row["query"]);
    observer.sql("COMMIT", &[]).unwrap();
    let error = peer.sql("SELECT 1/0", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"));
    let failed = status();
    assert_eq!(
        failed["state"],
        Value::Str("idle in transaction (aborted)".into())
    );
    assert_eq!(failed["in_xact"], Value::Bool(false));
    peer.sql("ROLLBACK", &[]).unwrap();
    observer.sql("BEGIN", &[]).unwrap();
    assert_eq!(status()["query"], Value::Str("ROLLBACK".into()));
    peer.close().unwrap();
    let departed = status();
    assert_eq!(departed["query"], Value::Str("ROLLBACK".into()));
    assert_eq!(departed["wait_event_type"], Value::Null);
    assert_eq!(departed["wait_event"], Value::Null);
    for sql in [ssl, gss] {
        assert_eq!(observer.sql(sql, &pid).unwrap().rows.len(), 1);
    }
    observer.sql("COMMIT", &[]).unwrap();
    for sql in [activity, ssl, gss] {
        assert!(observer.sql(sql, &pid).unwrap().rows.is_empty());
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn active_lock_wait_reports_the_outer_command_until_rollback(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &directory.path().join("activity"));
    observer
        .sql("CREATE TABLE activity_lock(i integer)", &[])
        .unwrap();
    let holder = observer.new_session().unwrap();
    let waiter = observer.new_session().unwrap();
    holder
        .sql(
            "BEGIN; LOCK TABLE activity_lock IN ACCESS EXCLUSIVE MODE",
            &[],
        )
        .unwrap();
    waiter.sql("SET lock_timeout='60s'; BEGIN", &[]).unwrap();
    let query = "LOCK TABLE activity_lock IN ACCESS SHARE MODE";
    let pid = waiter.backend_process_id();
    let params = [SQLParam::Scalar(Value::Int(i64::from(pid)))];
    let activity = "SELECT query, state, wait_event_type, wait_event FROM pg_catalog.pg_stat_activity WHERE pid=$1::integer";
    observer.sql("BEGIN", &[]).unwrap();
    let initial = observer.sql(activity, &params).unwrap().rows.remove(0);
    let schedule = crate::waits::LockWait::between(&observer, &waiter, &holder);
    let worker = std::thread::spawn(move || {
        let result = waiter.sql(query, &[]);
        (result, waiter)
    });
    let blocked = schedule.observed(&worker);
    let retained = observer.sql(activity, &params);
    let status = observer
        .sql("SELECT pg_catalog.pg_stat_clear_snapshot()", &[])
        .and_then(|_| observer.sql(activity, &params));
    holder.sql("ROLLBACK", &[]).unwrap();
    let (result, waiter) = worker.join().unwrap();
    result.unwrap();
    waiter.sql("ROLLBACK", &[]).unwrap();
    assert!(blocked);
    let retained = retained.unwrap().rows.remove(0);
    assert_eq!(retained["query"], initial["query"]);
    assert_eq!(retained["state"], Value::Str("idle in transaction".into()));
    assert_eq!(retained["wait_event"], Value::Str("relation".into()));
    let row = &status.unwrap().rows[0];
    for (column, expected) in [
        ("query", query),
        ("state", "active"),
        ("wait_event_type", "Lock"),
        ("wait_event", "relation"),
    ] {
        assert_eq!(row[column], Value::Str(expected.into()));
    }
    let idle_peer = observer.sql(activity, &params).unwrap().rows.remove(0);
    assert_eq!(idle_peer["query"], row["query"]);
    assert_eq!(idle_peer["state"], row["state"]);
    assert_eq!(idle_peer["wait_event"], Value::Str("ClientRead".into()));
    observer.sql("COMMIT", &[]).unwrap();

    waiter.sql("SET track_activities = off", &[]).unwrap();
    let idle = observer.sql("SELECT state, query, wait_event_type, wait_event FROM pg_catalog.pg_stat_activity WHERE pid=$1::integer", &[SQLParam::Scalar(Value::Int(i64::from(pid)))]).unwrap();
    let row = &idle.rows[0];
    assert_eq!(row["state"], Value::Str("disabled".into()));
    assert_eq!(row["query"], Value::Str(String::new()));
    assert_eq!(row["wait_event_type"], Value::Str("Client".into()));
    assert_eq!(row["wait_event"], Value::Str("ClientRead".into()));
}
