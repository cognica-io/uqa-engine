//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_full_and_incremental_restores, destination};
use super::{capture, prepare, repository, Engine, RestoreOptions, StorageReadControl, Value};
use crate::tests::providers::Provider;
use crate::tests::waits::LockWait;
use std::collections::BTreeMap;

fn can_read(db: &Engine, sql: &str) -> bool {
    match db.sql(sql, &[]) {
        Ok(result) => {
            assert_eq!(result.rows[0]["active"], Value::Bool(true));
            true
        }
        Err(error) => {
            assert_eq!(error.sqlstate(), Some("42501"), "{error}");
            false
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn lock_status_privileges_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added; CREATE ROLE view_only; CREATE ROLE routine_only; CREATE ROLE reader;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) FROM PUBLIC;
                GRANT SELECT ON pg_catalog.pg_locks TO kept, removed, view_only;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) TO kept, removed, routine_only", &[]).unwrap();
        },
        |db| {
            db.sql("REVOKE SELECT ON pg_catalog.pg_locks FROM PUBLIC, removed;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) FROM removed;
                GRANT SELECT ON pg_catalog.pg_locks TO added;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) TO added", &[]).unwrap();
        },
        |db| {
            ["kept", "removed", "added", "view_only", "routine_only", "reader"].map(|role| {
            db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
            let result = db.sql("SELECT has_table_privilege(current_user,'pg_catalog.pg_locks','SELECT') AS view,
                has_function_privilege(current_user,'pg_catalog.pg_lock_status()','EXECUTE') AS status,
                has_function_privilege(current_user,'pg_catalog.pg_blocking_pids(integer)','EXECUTE') AS blockers", &[]).unwrap();
            let [view, status, blockers] = ["view", "status", "blockers"].map(|col| match result.rows[0][col] {
                Value::Bool(value) => value,
                ref other => panic!("unexpected privilege for {role}.{col}: {other:?}"),
            });
            assert_eq!(can_read(db, "SELECT count(*) > 0 AS active FROM pg_catalog.pg_locks WHERE pid = pg_backend_pid()"), view && status);
            assert_eq!(can_read(db, "SELECT count(*) > 0 AS active FROM pg_catalog.pg_lock_status() WHERE pid = pg_backend_pid()"), status);
            assert_eq!(can_read(db, "SELECT cardinality(pg_catalog.pg_blocking_pids(pg_backend_pid())) = 0 AS active"), blockers);
            db.sql("RESET ROLE", &[]).unwrap();
            [view, status, blockers]
        })
        },
    );
    assert_eq!(
        initial,
        [
            [true; 3],
            [true; 3],
            [true, false, false],
            [true, false, false],
            [true; 3],
            [true, false, false]
        ]
    );
    assert_eq!(
        changed,
        [
            [true; 3],
            [false; 3],
            [true; 3],
            [true, false, false],
            [false, true, true],
            [false; 3]
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restoring_committed_rows_excludes_source_lock_owners_and_waiters(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    source
        .sql(
            "CREATE TABLE locked_rows(i integer); INSERT INTO locked_rows VALUES (1)",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repo, None);
    source
        .sql("INSERT INTO locked_rows VALUES (2)", &[])
        .unwrap();
    let waiter = match provider {
        Provider::Memory => None,
        _ => Some(source.new_session().unwrap()),
    };
    source
        .sql("BEGIN; SELECT i FROM locked_rows FOR UPDATE", &[])
        .unwrap();
    let worker = waiter.map(|waiter| {
        let wait = LockWait::between(&source, &waiter, &source);
        let worker = std::thread::spawn(move || {
            waiter
                .sql(
                    "BEGIN; LOCK TABLE locked_rows IN ACCESS EXCLUSIVE MODE; ROLLBACK",
                    &[],
                )
                .unwrap();
        });
        assert!(wait.observed(&worker));
        worker
    });
    let locks = "SELECT mode,granted FROM pg_catalog.pg_locks WHERE relation='locked_rows'::regclass AND mode IN ('RowShareLock','AccessExclusiveLock')";
    let active = source.sql(locks, &[]).unwrap();
    assert!(active
        .rows
        .iter()
        .any(|row| row["mode"] == Value::Str("RowShareLock".into())
            && row["granted"] == Value::Bool(true)));
    assert_eq!(
        active
            .rows
            .iter()
            .any(|row| row["granted"] == Value::Bool(false)),
        worker.is_some()
    );
    let child = capture(&source, &repo, Some(parent.backup()));
    let full = capture(&source, &repo, None);
    for (name, root) in [("child", child), ("full", full)] {
        let control = StorageReadControl::with_limit(32 << 20);
        let mut job = Engine::new()
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &directory.path().join(name)),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert!(restored.sql(locks, &[]).unwrap().rows.is_empty(), "{name}");
        restored
            .sql(
                "BEGIN; LOCK TABLE locked_rows IN ACCESS EXCLUSIVE MODE NOWAIT",
                &[],
            )
            .unwrap();
        let rows = restored
            .sql("SELECT i FROM locked_rows ORDER BY i", &[])
            .unwrap()
            .rows;
        assert_eq!(
            rows.iter().map(|row| row["i"].clone()).collect::<Vec<_>>(),
            [Value::Int(1), Value::Int(2)]
        );
        restored.sql("COMMIT", &[]).unwrap();
    }
    source.sql("ROLLBACK", &[]).unwrap();
    if let Some(worker) = worker {
        worker.join().unwrap();
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_relation_locks_use_the_snapshot_catalog_oids(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE original(v int); CREATE TABLE unchanged(v int); CREATE TABLE retired(v int)", &[]).unwrap();
        },
        |db| {
            db.sql("ALTER TABLE original RENAME TO moved; CREATE TABLE original(v int); DROP TABLE retired", &[]).unwrap();
        },
        |db| {
            let catalog = db
                .sql(
                    "SELECT relname, oid::bigint AS oid FROM pg_class
                 WHERE relnamespace='public'::regnamespace
                 AND relname IN ('original','moved','unchanged','retired')",
                    &[],
                )
                .unwrap();
            let inventory = catalog
                .rows
                .into_iter()
                .map(|row| {
                    let (Value::Str(name), Value::Int(oid)) = (&row["relname"], &row["oid"]) else {
                        panic!("invalid relation address")
                    };
                    (name.clone(), *oid)
                })
                .collect::<BTreeMap<_, _>>();
            db.sql("BEGIN; LOCK original, unchanged IN ACCESS SHARE MODE", &[])
                .unwrap();
            let locks = db.sql(
                "SELECT relation::oid::bigint AS oid, fastpath FROM pg_locks
                 WHERE pid=pg_backend_pid() AND relation IN ('original'::regclass,'unchanged'::regclass)
                 AND granted AND mode='AccessShareLock' ORDER BY 1", &[],
            ).unwrap().rows;
            let mut expected = [inventory["original"], inventory["unchanged"]];
            expected.sort_unstable();
            assert_eq!(locks.len(), expected.len());
            for (row, oid) in locks.iter().zip(expected) {
                assert_eq!(row["oid"], Value::Int(oid));
                assert_eq!(row["fastpath"], Value::Bool(true));
            }
            db.sql("ROLLBACK", &[]).unwrap();
            inventory
        },
    );
    assert_eq!(initial["original"], changed["moved"]);
    assert_ne!(initial["original"], changed["original"]);
    assert_eq!(initial["unchanged"], changed["unchanged"]);
    assert!(initial.contains_key("retired") && !changed.contains_key("retired"));
}
