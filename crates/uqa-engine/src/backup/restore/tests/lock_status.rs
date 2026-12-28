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
fn restored_catalog_grants_lock_the_rows_read_by_sql(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE reader; CREATE SCHEMA reports; CREATE TABLE reports.items(retired int, v int, w int);
                ALTER TABLE reports.items DROP COLUMN retired;
                GRANT USAGE ON SCHEMA reports TO reader; GRANT SELECT(v), UPDATE(w) ON reports.items TO reader", &[]).unwrap();
        },
        |db| {
            db.sql("REVOKE USAGE ON SCHEMA reports FROM reader; REVOKE SELECT(v) ON reports.items FROM reader;
                GRANT INSERT, SELECT(w) ON reports.items TO reader", &[]).unwrap();
        },
        |db| {
            let privileges = db
                .sql(
                    "SELECT has_schema_privilege('reader','reports','USAGE') AS usage,
                has_table_privilege('reader','reports.items','INSERT') AS insert_rows,
                has_column_privilege('reader','reports.items','v','SELECT') AS read_v,
                has_column_privilege('reader','reports.items','w','SELECT') AS read_w,
                has_column_privilege('reader','reports.items','w','UPDATE') AS update_w",
                    &[],
                )
                .unwrap();
            let peer = match provider {
                Provider::Memory => None,
                _ => Some(db.new_session().unwrap()),
            };
            db.sql(
                "BEGIN; GRANT USAGE ON SCHEMA reports TO reader;
                GRANT UPDATE, SELECT(v) ON reports.items TO reader",
                &[],
            )
            .unwrap();
            let scans = [
                "SELECT oid FROM pg_namespace WHERE nspname='reports'",
                "SELECT oid FROM pg_class WHERE oid='reports.items'::regclass",
                "SELECT attnum FROM pg_attribute WHERE attrelid='reports.items'::regclass AND attname='v'",
            ];
            let dropped = peer.as_ref().unwrap_or(db).sql("SELECT attnum FROM pg_attribute WHERE attrelid='reports.items'::regclass AND attisdropped FOR UPDATE NOWAIT", &[]).unwrap();
            assert_eq!(dropped.rows[0]["attnum"], Value::Int(1));
            for scan in scans {
                if let Some(peer) = &peer {
                    assert!(peer
                        .sql(&format!("{scan} FOR UPDATE SKIP LOCKED"), &[])
                        .unwrap()
                        .rows
                        .is_empty());
                }
                assert_eq!(
                    db.sql(&format!("{scan} FOR UPDATE NOWAIT"), &[])
                        .unwrap()
                        .rows
                        .len(),
                    1
                );
            }
            db.sql("ROLLBACK", &[]).unwrap();
            for scan in scans {
                assert_eq!(
                    peer.as_ref()
                        .unwrap_or(db)
                        .sql(&format!("{scan} FOR UPDATE NOWAIT"), &[])
                        .unwrap()
                        .rows
                        .len(),
                    1
                );
            }
            ["usage", "insert_rows", "read_v", "read_w", "update_w"]
                .map(|field| privileges.rows[0][field].clone())
        },
    );
    assert_eq!(initial, [true, false, true, false, true].map(Value::Bool));
    assert_eq!(changed, [false, true, false, true, true].map(Value::Bool));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn lock_and_wait_event_privileges_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added; CREATE ROLE view_only; CREATE ROLE routine_only; CREATE ROLE reader;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer), pg_catalog.pg_get_wait_events() FROM PUBLIC;
                GRANT SELECT ON pg_catalog.pg_locks TO kept, removed, view_only;
                GRANT SELECT ON pg_catalog.pg_wait_events TO kept, added, view_only;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_wait_events() TO kept, added, routine_only;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) TO kept, removed, routine_only", &[]).unwrap();
        },
        |db| {
            db.sql("REVOKE SELECT ON pg_catalog.pg_locks FROM PUBLIC, removed;
                REVOKE SELECT ON pg_catalog.pg_wait_events FROM PUBLIC, added;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_get_wait_events() FROM added;
                GRANT SELECT ON pg_catalog.pg_wait_events TO removed;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_wait_events() TO removed;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) FROM removed;
                GRANT SELECT ON pg_catalog.pg_locks TO added;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_lock_status(), pg_catalog.pg_blocking_pids(integer) TO added", &[]).unwrap();
        },
        |db| {
            ["kept", "removed", "added", "view_only", "routine_only", "reader"].map(|role| {
            db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
            let result = db.sql("SELECT has_table_privilege(current_user,'pg_catalog.pg_locks','SELECT') AS view,
                has_function_privilege(current_user,'pg_catalog.pg_lock_status()','EXECUTE') AS status,
                has_function_privilege(current_user,'pg_catalog.pg_blocking_pids(integer)','EXECUTE') AS blockers,
                has_table_privilege(current_user,'pg_catalog.pg_wait_events','SELECT') AS definitions,
                has_function_privilege(current_user,'pg_catalog.pg_get_wait_events()','EXECUTE') AS events", &[]).unwrap();
            let privileges = ["view", "status", "blockers", "definitions", "events"].map(|col| match result.rows[0][col] {
                Value::Bool(value) => value,
                ref other => panic!("unexpected privilege for {role}.{col}: {other:?}"),
            });
            let [view, status, blockers, definitions, events] = privileges;
            assert_eq!(can_read(db, "SELECT count(*) > 0 AS active FROM pg_catalog.pg_locks WHERE pid = pg_backend_pid()"), view && status);
            assert_eq!(can_read(db, "SELECT count(*) > 0 AS active FROM pg_catalog.pg_lock_status() WHERE pid = pg_backend_pid()"), status);
            assert_eq!(can_read(db, "SELECT cardinality(pg_catalog.pg_blocking_pids(pg_backend_pid())) = 0 AS active"), blockers);
            assert_eq!(can_read(db, "SELECT count(*) = 273 AS active FROM pg_catalog.pg_wait_events"), definitions && events);
            assert_eq!(can_read(db, "SELECT count(*) = 273 AS active FROM pg_catalog.pg_get_wait_events()"), events);
            db.sql("RESET ROLE", &[]).unwrap();
            privileges
        })
        },
    );
    assert_eq!(
        initial,
        [
            [true; 5],
            [true, true, true, true, false],
            [true, false, false, true, true],
            [true, false, false, true, false],
            [true; 5],
            [true, false, false, true, false]
        ]
    );
    assert_eq!(
        changed,
        [
            [true; 5],
            [false, false, false, true, true],
            [true, true, true, false, false],
            [true, false, false, true, false],
            [false, true, true, false, true],
            [false; 5]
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
            "CREATE TABLE locked_rows(i integer); INSERT INTO locked_rows VALUES (1);
             CREATE VIEW wait_event_names AS SELECT (w.entry).name AS name
             FROM (SELECT pg_catalog.pg_get_wait_events() AS entry) AS w",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repo, None);
    source
        .sql("INSERT INTO locked_rows VALUES (2)", &[])
        .unwrap();
    let sessions = match provider {
        Provider::Memory => None,
        _ => Some([source.new_session().unwrap(), source.new_session().unwrap()]),
    };
    source
        .sql("BEGIN; SELECT i FROM locked_rows FOR UPDATE", &[])
        .unwrap();
    let waiters = sessions.map(|[writer, reader]| queued_relation_waiters(&source, writer, reader));
    let locks = "SELECT mode,granted FROM pg_catalog.pg_locks WHERE relation='locked_rows'::regclass AND mode IN ('RowShareLock','AccessExclusiveLock')";
    let active = source.sql(locks, &[]).unwrap();
    let wait_descriptions = "SELECT l.pid,l.mode,w.description FROM pg_catalog.pg_locks AS l
        JOIN pg_catalog.pg_wait_events AS w ON w.type='Lock' AND w.name=l.locktype
        WHERE NOT l.granted AND l.relation='locked_rows'::regclass";
    let observed = source.sql(wait_descriptions, &[]).unwrap().rows;
    if let Some(waiters) = &waiters {
        for ((pid, _), mode) in waiters
            .iter()
            .zip(["AccessExclusiveLock", "AccessShareLock"])
        {
            let mut matching = observed
                .iter()
                .filter(|row| row["pid"] == Value::Int(i64::from(*pid)));
            let wait = matching.next().expect("scheduled backend is waiting");
            assert_eq!(wait["mode"], Value::Str(mode.into()));
            assert_eq!(
                wait["description"],
                Value::Str("Waiting to acquire a lock on a relation".into())
            );
            assert!(
                matching.next().is_none(),
                "duplicate wait for PID {pid}: {observed:?}"
            );
        }
    } else {
        assert!(observed.is_empty());
    }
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
        waiters.is_some()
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
        assert!(
            restored
                .sql(wait_descriptions, &[])
                .unwrap()
                .rows
                .is_empty(),
            "{name}"
        );
        assert!(can_read(&restored, "SELECT count(*) = 1 AS active FROM pg_catalog.pg_wait_events WHERE type='Lock' AND name='relation'"));
        assert!(can_read(
            &restored,
            "SELECT count(*) = 273 AND count(DISTINCT name) > 1 AS active FROM wait_event_names"
        ));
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
    for (_, worker) in waiters.into_iter().flatten() {
        worker.join().unwrap();
    }
}

fn queued_relation_waiters(
    holder: &Engine,
    writer: Engine,
    reader: Engine,
) -> [(i32, std::thread::JoinHandle<()>); 2] {
    let writer_wait = LockWait::between(holder, &writer, holder);
    let reader_wait = LockWait::between(holder, &reader, &writer);
    let start = |session: Engine, sql: &'static str, wait: LockWait<'_>| {
        let pid = session.backend_process_id();
        let worker = std::thread::spawn(move || {
            session.sql(sql, &[]).unwrap();
        });
        assert!(wait.observed(&worker));
        (pid, worker)
    };
    [
        start(
            writer,
            "BEGIN; LOCK TABLE locked_rows IN ACCESS EXCLUSIVE MODE; ROLLBACK",
            writer_wait,
        ),
        start(reader, "SELECT i FROM locked_rows", reader_wait),
    ]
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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn namespace_versions_and_retired_addresses_survive_full_and_incremental_restore(
    #[case] provider: Provider,
) {
    fn address(db: &Engine, name: &str) -> Option<uqa_core::TupleLocation> {
        let view = db.catalog_read_view();
        let tuple = view.snapshot().definitions.schemas.get(name)?.tuple?;
        view.namespace_tuple_location(u64::try_from(tuple.oid).unwrap())
    }
    let retire_highest = |db: &Engine| {
        db.sql("CREATE SCHEMA highest", &[]).unwrap();
        let location = address(db, "highest").unwrap();
        db.sql("DROP SCHEMA highest", &[]).unwrap();
        location
    };
    let first_retired = std::cell::Cell::new(None);
    let second_retired = std::cell::Cell::new(None);
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE ns_reader; CREATE SCHEMA rewritten; CREATE SCHEMA stable; CREATE SCHEMA deleted", &[]).unwrap();
            let old = address(db, "rewritten").unwrap();
            db.sql("BEGIN; GRANT USAGE ON SCHEMA rewritten TO ns_reader", &[])
                .unwrap();
            let private = address(db, "rewritten").unwrap();
            assert_ne!(private, old);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(address(db, "rewritten"), Some(old));
            first_retired.set(Some(retire_highest(db)));
        },
        |db| {
            db.sql("GRANT USAGE ON SCHEMA rewritten TO ns_reader; ALTER SCHEMA rewritten RENAME TO renamed; DROP SCHEMA deleted; CREATE SCHEMA added", &[]).unwrap();
            second_retired.set(Some(retire_highest(db)));
        },
        |db| {
            let names = [
                "rewritten",
                "stable",
                "deleted",
                "renamed",
                "added",
                "public",
            ];
            let positions = names.map(|name| address(db, name));
            if db.is_persistent() {
                let peer = db.new_session().unwrap();
                assert!(uqa_core::memory::RetainedValue::ptr_eq(
                    &db.durable.schemas.snapshot(),
                    &peer.durable.schemas.snapshot()
                ));
                assert_eq!(names.map(|name| address(&peer, name)), positions);
            }
            let current = positions
                .iter()
                .flatten()
                .copied()
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(current.len(), positions.iter().flatten().count());
            db.sql("BEGIN; CREATE SCHEMA position_probe", &[]).unwrap();
            let next = address(db, "position_probe").unwrap();
            let retired = if positions[0].is_some() {
                first_retired.get()
            } else {
                second_retired.get()
            };
            assert!(next > retired.unwrap(), "reissued a deleted namespace slot");
            assert!(!current.contains(&next));
            db.sql("ROLLBACK", &[]).unwrap();
            positions
        },
    );
    assert!(initial[0].is_some() && changed[0].is_none());
    assert_eq!(initial[1], changed[1]);
    assert!(initial[2].is_some() && changed[2].is_none());
    assert!(initial[3].is_none() && changed[3].is_some());
    assert_ne!(initial[0], changed[3]);
    assert!(initial[4].is_none() && changed[4].is_some());
    assert_eq!(initial[5], changed[5]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn relation_and_attribute_versions_survive_full_and_incremental_restore(
    #[case] provider: Provider,
) {
    use uqa_core::{catalog_acl::RelationTupleLocations, RelationIdentity};
    fn positions(db: &Engine, name: &str) -> RelationTupleLocations {
        db.catalog_read_view().snapshot().tables[&RelationIdentity::new("public", name)]
            .security
            .tuple_locations
            .clone()
    }
    let retire_highest = |db: &Engine| {
        db.sql("CREATE TABLE highest(v integer)", &[]).unwrap();
        let last = positions(db, "highest");
        db.sql("DROP TABLE highest", &[]).unwrap();
        (last.relation.unwrap(), last.columns["v"])
    };
    let first_retired = std::cell::Cell::new(None);
    let second_retired = std::cell::Cell::new(None);
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE catalog_reader; CREATE TABLE items(v int, w int, retired int, stable int); CREATE TABLE untouched(v int)", &[]).unwrap();
            let old = positions(db, "items");
            db.sql("BEGIN; GRANT SELECT(v) ON items TO catalog_reader", &[])
                .unwrap();
            let private = positions(db, "items");
            assert_ne!(old.columns["v"], private.columns["v"]);
            assert_eq!(old.relation, private.relation);
            assert_eq!(old.columns["stable"], private.columns["stable"]);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(positions(db, "items"), old);
            first_retired.set(Some(retire_highest(db)));
        },
        |db| {
            db.sql(
                "GRANT SELECT(v), INSERT ON items TO catalog_reader;
                ALTER TABLE items RENAME COLUMN w TO renamed;
                ALTER TABLE items DROP COLUMN retired;
                ALTER TABLE items ADD COLUMN retired text",
                &[],
            )
            .unwrap();
            second_retired.set(Some(retire_highest(db)));
        },
        |db| {
            let items = positions(db, "items");
            let untouched = positions(db, "untouched");
            let floor = if items.columns.contains_key("renamed") {
                &second_retired
            } else {
                &first_retired
            };
            let (last_class, last_attribute) = floor.get().unwrap();
            db.sql("BEGIN; CREATE TABLE position_probe(v int)", &[])
                .unwrap();
            let probe = positions(db, "position_probe");
            assert!(
                probe.relation.unwrap() > last_class,
                "reissued a deleted relation slot"
            );
            assert!(
                probe.columns["v"] > last_attribute,
                "reissued a deleted attribute slot"
            );
            db.sql("ROLLBACK", &[]).unwrap();
            (items, untouched)
        },
    );
    assert_eq!(initial.1, changed.1);
    let (old, new) = (initial.0, changed.0);
    assert_ne!(old.relation.unwrap(), new.relation.unwrap());
    assert_ne!(old.columns["v"], new.columns["v"]);
    assert_eq!(old.columns["stable"], new.columns["stable"]);
    assert!(!new.columns.contains_key("w"));
    assert_ne!(old.columns["w"], new.columns["renamed"]);
    assert_ne!(old.columns["retired"], new.columns["retired"]);
    let dropped = new
        .columns
        .iter()
        .find(|(name, _)| name.contains("pg.dropped"))
        .unwrap()
        .1;
    assert_ne!(*dropped, old.columns["retired"]);
    assert_ne!(*dropped, new.columns["retired"]);
}
