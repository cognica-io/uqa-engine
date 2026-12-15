//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The global identifier and grants have one lifetime across connections,
//! including connections opened before the transfer or after a process exit.

use super::{wait_for_event, Client, Engine, Path, SQLParam, Value, KEY};

const PREPARE: &str = "BEGIN; UPDATE pending SET value = 2;
    LOCK TABLE pending_relation IN ACCESS EXCLUSIVE MODE;
    PREPARE TRANSACTION 'transfer'";

fn check_pending(db: &Engine) {
    let sql = |query: &str| db.sql(query, &[]).unwrap().rows;
    let pending = sql("SELECT transaction,gid FROM pg_catalog.pg_prepared_xacts");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["gid"], Value::Str("transfer".into()));
    let grants = sql("SELECT transactionid FROM pg_locks WHERE pid IS NULL AND locktype='transactionid' AND granted");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["transactionid"], pending[0]["transaction"]);
    assert_eq!(sql("SELECT value FROM pending")[0]["value"], Value::Int(1));
    for query in [
        "SELECT value FROM pending FOR UPDATE NOWAIT",
        "BEGIN; LOCK TABLE pending_relation IN ACCESS SHARE MODE NOWAIT",
    ] {
        let error = db.sql(query, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("55P03"), "{error}");
    }
    db.sql("ROLLBACK", &[]).unwrap();
}

pub(super) fn wait_in_peer(peer: &Engine, command: &str, path: &Path) {
    if command == "wait_row" {
        let rows = peer
            .sql("SELECT value FROM pending FOR UPDATE", &[])
            .unwrap()
            .rows;
        assert_eq!(rows[0]["value"], Value::Int(2));
    } else {
        peer.sql("SELECT * FROM pending_relation", &[]).unwrap();
    }
    std::fs::write(path.with_extension("released"), []).unwrap();
}

fn wait_for_owner(db: &Engine, client: &mut Client, pid: i64, crash: bool) {
    let (command, event) = if crash {
        ("wait_relation", "relation")
    } else {
        ("wait_row", "transactionid")
    };
    client.command(command);
    let param = [SQLParam::Scalar(Value::Int(pid))];
    wait_for_event(db, &param, event);
    let rows = db
        .sql("SELECT pg_blocking_pids($1::integer) AS blockers", &param)
        .unwrap()
        .rows;
    let Value::Array(blockers) = &rows[0]["blockers"] else {
        panic!("expected prepared owner")
    };
    assert_eq!(blockers.elements(), &[Value::Int(0)]);
}

pub(super) fn in_peer(db: &Engine, command: &str, path: &Path) {
    match command {
        "prepare" => {
            db.sql(PREPARE, &[]).unwrap();
        }
        "inspect" => check_pending(db),
        "finish" => {
            check_pending(db);
            db.sql("COMMIT PREPARED 'transfer'", &[]).unwrap();
        }
        _ => unreachable!(),
    }
    std::fs::write(path.with_extension(command), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1, false)]
#[case::sqlite_kv(2, false)]
#[case::encrypted_sqlite(1, true)]
fn detached_grants_follow_the_journal_across_processes(
    #[case] provider: usize,
    #[case] encrypted: bool,
    #[values(false, true)] crash: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("prepared.db");
    let storage = if encrypted {
        let connection = uqa_storage_sqlite::ManagedConnection::open_encrypted(&path, KEY).unwrap();
        std::sync::Arc::new(uqa_storage_sqlite::SQLiteStorageProvider::new(connection))
    } else {
        crate::persistent_test_provider(provider, &path)
    };
    let db = uqa_engine::DatabaseStartup::default()
        .with_max_prepared_transactions(1)
        .unwrap()
        .from_persistent_provider(storage, None, &[])
        .unwrap();
    db.sql(
        "CREATE ROLE reporter LOGIN; CREATE TABLE pending(value int);
            INSERT INTO pending VALUES(1); CREATE TABLE pending_relation(id int);
            GRANT SELECT, UPDATE ON pending TO reporter;
            GRANT SELECT ON pending_relation TO reporter",
        &[],
    )
    .unwrap();
    let connect = || {
        let mut client = Client::start(provider, &path, encrypted);
        let ready = path.with_extension("ready");
        client.wait_for(&ready);
        let pid = std::fs::read_to_string(&ready)
            .unwrap()
            .parse::<i64>()
            .unwrap();
        std::fs::remove_file(ready).unwrap();
        (client, pid)
    };
    let (mut before, _) = connect();
    let finisher = if crash {
        before.command("prepare");
        before.wait_for(&path.with_extension("prepare"));
        before.finish(true);
        None
    } else {
        db.sql(PREPARE, &[]).unwrap();
        Some(before)
    };
    check_pending(&db);
    let (mut after, pid) = connect();
    after.command("inspect");
    after.wait_for(&path.with_extension("inspect"));
    wait_for_owner(&db, &mut after, pid, crash);
    for (gid, expected) in [("transfer", "42710"), ("another", "53200")] {
        let error = db
            .sql(&format!("BEGIN; PREPARE TRANSACTION '{gid}'"), &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some(expected), "{error}");
    }
    if let Some(mut before) = finisher {
        before.command("finish");
        before.wait_for(&path.with_extension("finish"));
        before.finish(false);
    } else {
        db.sql("ROLLBACK PREPARED 'transfer'", &[]).unwrap();
    }
    after.wait_for(&path.with_extension("released"));
    after.finish(false);
    assert!(db
        .sql("SELECT gid FROM pg_prepared_xacts", &[])
        .unwrap()
        .rows
        .is_empty());
    assert!(db
        .sql("SELECT * FROM pg_locks WHERE pid IS NULL", &[])
        .unwrap()
        .rows
        .is_empty());
    db.sql(
        "BEGIN; LOCK TABLE pending_relation IN ACCESS SHARE MODE NOWAIT",
        &[],
    )
    .unwrap();
    let rows = db
        .sql("SELECT value FROM pending FOR UPDATE NOWAIT", &[])
        .unwrap()
        .rows;
    assert_eq!(rows[0]["value"], Value::Int(if crash { 1 } else { 2 }));
    db.sql("COMMIT", &[]).unwrap();
}
