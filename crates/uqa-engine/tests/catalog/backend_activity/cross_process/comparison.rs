//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same typed reservation must work across client processes and retire on disconnection.

use super::{open_database, Client, Engine, Path, Value};
use crate::waits::blocked_by;

pub(super) fn reserve(peer: &Engine, database: &Path) {
    peer.sql("BEGIN; INSERT INTO magnitudes VALUES (17)", &[])
        .unwrap();
    std::fs::write(database.with_extension("reserved"), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1, false)]
#[case::sqlite_kv(2, false)]
#[case::encrypted_sqlite(1, true)]
fn an_equal_key_waits_across_processes_and_a_different_key_does_not(
    #[case] provider: usize,
    #[case] encrypted: bool,
    #[values(false, true)] crash: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("magnitude.db");
    let db = open_database(provider, &database, encrypted);
    db.sql("CREATE ROLE reporter LOGIN;
        CREATE TABLE magnitudes(n int);
        GRANT ALL ON magnitudes TO reporter;
        CREATE FUNCTION compare_magnitude(a int,b int) RETURNS int LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT pg_catalog.btint4cmp(abs(a),abs(b)) $$;
        CREATE OPERATOR CLASS magnitude_ops FOR TYPE int USING btree AS FUNCTION 1 compare_magnitude(int,int);
        CREATE UNIQUE INDEX magnitude_key ON magnitudes(n magnitude_ops)", &[]).unwrap();
    let mut client = Client::start(provider, &database, encrypted);
    let ready = database.with_extension("ready");
    client.wait_for(&ready);
    let holder_pid = std::fs::read_to_string(ready).unwrap().parse().unwrap();
    client.command("reserve_magnitude");
    client.wait_for(&database.with_extension("reserved"));
    let waiter = db.new_session().unwrap();
    let pid = waiter.backend_process_id();
    let worker = std::thread::spawn(move || {
        waiter.sql(
            "SET lock_timeout='60s'; INSERT INTO magnitudes VALUES (-17)",
            &[],
        )
    });
    let observed = blocked_by(&db, pid, holder_pid, || worker.is_finished());
    db.sql(
        "SET lock_timeout='60s'; INSERT INTO magnitudes VALUES (-18)",
        &[],
    )
    .unwrap();
    if !crash {
        client.command("commit_magnitude");
    }
    client.finish(crash);
    let result = worker.join().unwrap();
    assert!(
        observed,
        "uncommitted magnitude did not block the equivalent key: {result:?}"
    );
    if crash {
        result.unwrap();
    } else {
        let error = result.unwrap_err();
        assert_eq!(error.sqlstate(), Some("23505"), "{error:?}");
    }
    let rows = db
        .sql("SELECT n FROM magnitudes ORDER BY n", &[])
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["n"], Value::Int(-18));
    assert_eq!(rows[1]["n"], Value::Int(if crash { -17 } else { 17 }));
    db.close().unwrap();
}
