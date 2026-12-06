//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The original conflicting row member determines the heavyweight wait, including across subcommit.

use super::{owned, Engine, Provider};
use crate::tests::waits::COMPLETION;
use std::{thread::JoinHandle, time::Instant};
use uqa_core::Value;
use uqa_sql::SQLParam;

pub(super) fn observed_xid_wait<T>(
    observer: &Engine,
    pid: i32,
    xid: u32,
    worker: &JoinHandle<T>,
) -> Option<Value> {
    let deadline = Instant::now() + COMPLETION;
    let params = [SQLParam::Scalar(Value::Int(i64::from(pid)))];
    loop {
        let result = observer.sql(
            "SELECT transactionid, waitstart FROM pg_locks WHERE pid=$1::integer AND locktype='transactionid' AND mode='ShareLock' AND NOT granted AND NOT fastpath AND waitstart IS NOT NULL",
            &params,
        ).unwrap();
        if let [row] = result.rows.as_slice() {
            if row["transactionid"] == Value::Int(i64::from(xid)) {
                return Some(row["waitstart"].clone());
            }
        }
        if worker.is_finished() || Instant::now() >= deadline {
            return None;
        }
        std::thread::yield_now();
    }
}

#[rstest::rstest]
#[case::namespace(
    "pg_namespace",
    "GRANT USAGE ON SCHEMA app TO reader",
    "SELECT oid FROM pg_namespace WHERE nspname='app'",
    None
)]
#[case::relation(
    "pg_class",
    "GRANT SELECT ON app.items TO reader",
    "SELECT oid FROM pg_class WHERE oid='app.items'::regclass",
    None
)]
#[case::attribute(
    "pg_attribute",
    "GRANT SELECT(v) ON app.items TO reader",
    "SELECT attnum FROM pg_attribute WHERE attrelid='app.items'::regclass AND attname='v'",
    None
)]
#[case::builtin_relation(
    "pg_class",
    "GRANT UPDATE ON pg_catalog.pg_namespace TO reader",
    "SELECT oid FROM pg_class WHERE oid='pg_catalog.pg_namespace'::regclass",
    Some(16)
)]
#[case::builtin_attribute(
    "pg_attribute",
    "GRANT UPDATE(nspname) ON pg_catalog.pg_namespace TO reader",
    "SELECT attnum FROM pg_attribute WHERE attrelid='pg_catalog.pg_namespace'::regclass AND attname='nspname'",
    Some(402)
)]
fn catalog_writers_queue_behind_the_admitted_transaction_waiter(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
    #[case] catalog: &str,
    #[case] grant: &'static str,
    #[case] scan: &str,
    #[case] bootstrap_offset: Option<u16>,
    #[values(false, true)] scan_holds_row: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let holder = provider.open(&directory.path().join("catalog_writers.db"));
    holder
        .sql(
            "CREATE ROLE reader; CREATE SCHEMA app; CREATE TABLE app.items(retired int, v int);
             ALTER TABLE app.items DROP COLUMN retired",
            &[],
        )
        .unwrap();
    let first = holder.new_session().unwrap();
    let second = holder.new_session().unwrap();
    let observer = holder.new_session().unwrap();
    let expected_location = if let Some(offset) = bootstrap_offset {
        uqa_core::TupleLocation::new(0, offset).unwrap()
    } else {
        let snapshot = holder.catalog_read_view();
        let state = snapshot.snapshot();
        let table = &state.tables[&uqa_core::RelationIdentity::new("app", "items")];
        match catalog {
            "pg_namespace" => state.definitions.schemas["app"]
                .tuple
                .unwrap()
                .location
                .unwrap(),
            "pg_class" => table.security.tuple_locations.relation.unwrap(),
            "pg_attribute" => table.security.tuple_locations.columns["v"],
            _ => unreachable!(),
        }
    };
    let holder_pid = holder.backend_process_id();
    let first_pid = first.backend_process_id();
    let second_pid = second.backend_process_id();
    if scan_holds_row {
        let result = holder
            .sql(&format!("BEGIN; {scan} FOR NO KEY UPDATE"), &[])
            .unwrap();
        assert_eq!(result.rows.len(), 1);
    } else {
        holder.sql(&format!("BEGIN; {grant}"), &[]).unwrap();
    }
    let denied = observer
        .sql(&format!("{scan} FOR UPDATE NOWAIT"), &[])
        .unwrap_err();
    assert_eq!(denied.sqlstate(), Some("55P03"));
    let dropped = observer.sql("SELECT attnum FROM pg_attribute WHERE attrelid='app.items'::regclass AND attisdropped FOR UPDATE NOWAIT", &[]).unwrap();
    assert_eq!(dropped.rows[0]["attnum"], Value::Int(1));
    assert!(observer
        .sql(&format!("{scan} FOR UPDATE SKIP LOCKED"), &[])
        .unwrap()
        .rows
        .is_empty());
    assert_eq!(
        observer
            .sql(&format!("{scan} FOR KEY SHARE NOWAIT"), &[])
            .unwrap()
            .rows
            .len(),
        1
    );
    let xid = owned(&holder).1[0];
    let write = |session: Engine| {
        std::thread::spawn(move || {
            session.sql(
                &format!("SET lock_timeout='60s'; BEGIN; {grant}; ROLLBACK"),
                &[],
            )
        })
    };
    let first = write(first);
    let waiting_on_xid = observed_xid_wait(&observer, first_pid, xid, &first).is_some();
    let second = write(second);
    let queued =
        crate::tests::waits::blocked_by(&observer, second_pid, first_pid, || second.is_finished());
    let blockers = |pid| observer.row_locks.blocking_pids(pid).unwrap();
    let active = (blockers(first_pid), blockers(second_pid));
    let tuple_locks = format!(
        "SELECT pid, page, tuple, granted, waitstart IS NOT NULL AS waiting FROM pg_locks
         WHERE pid IN ({first_pid}, {second_pid}) AND locktype='tuple' AND mode='ExclusiveLock'
         AND NOT fastpath AND relation='pg_catalog.{catalog}'::regclass ORDER BY granted DESC"
    );
    let observed = observer.sql(&tuple_locks, &[]);
    holder.sql("ROLLBACK", &[]).unwrap();
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();
    assert!(waiting_on_xid);
    assert!(queued);
    assert_eq!(active, (vec![holder_pid], vec![first_pid]));
    let records = observed.unwrap().rows;
    assert_eq!(records.len(), 2, "{records:?}");
    let (Value::Int(page), Value::Int(item)) = (&records[0]["page"], &records[0]["tuple"]) else {
        panic!("missing {catalog} tuple position: {records:?}");
    };
    let location =
        uqa_core::TupleLocation::new(u32::try_from(*page).unwrap(), u16::try_from(*item).unwrap())
            .expect("valid catalog tuple address");
    assert_eq!(location, expected_location);
    for (record, (pid, granted)) in records.iter().zip([(first_pid, true), (second_pid, false)]) {
        assert_eq!(record["pid"], Value::Int(i64::from(pid)));
        assert_eq!(record["granted"], Value::Bool(granted));
        assert_eq!(record["waiting"], Value::Bool(!granted));
        assert_eq!(record["page"], Value::Int(i64::from(location.block())));
        assert_eq!(record["tuple"], Value::Int(i64::from(location.offset())));
    }
    assert!(observer.sql(&tuple_locks, &[]).unwrap().rows.is_empty());
    assert!(blockers(first_pid).is_empty());
    assert!(blockers(second_pid).is_empty());
}

// Entries follow PostgreSQL 18.4 for KEY SHARE, SHARE, NO KEY UPDATE and UPDATE requests.
#[rstest::rstest]
#[case::key_share_to_share("KEY SHARE", "SHARE", [None, None, Some(1), Some(0)])]
#[case::key_share_to_no_key_update("KEY SHARE", "NO KEY UPDATE", [None, Some(1), Some(1), Some(0)])]
#[case::key_share_to_update("KEY SHARE", "UPDATE", [Some(1), Some(1), Some(1), Some(0)])]
#[case::share_to_no_key_update("SHARE", "NO KEY UPDATE", [None, Some(1), Some(0), Some(0)])]
#[case::share_to_update("SHARE", "UPDATE", [Some(1), Some(1), Some(0), Some(0)])]
#[case::no_key_update_to_update("NO KEY UPDATE", "UPDATE", [Some(1), Some(0), Some(0), Some(0)])]
fn stronger_savepoint_mark_waits_on_the_first_conflicting_member(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
    #[case] parent: &str,
    #[case] child: &str,
    #[case] expected: [Option<usize>; 4],
) {
    let directory = tempfile::tempdir().unwrap();
    let holder = provider.open(&directory.path().join("row_members.db"));
    holder
        .sql(
            "CREATE TABLE marked(i int); INSERT INTO marked VALUES (1)",
            &[],
        )
        .unwrap();
    let observer = holder.new_session().unwrap();
    for (wanted, expected) in ["KEY SHARE", "SHARE", "NO KEY UPDATE", "UPDATE"]
        .into_iter()
        .zip(expected)
    {
        let waiter = holder.new_session().unwrap();
        let pid = waiter.backend_process_id();
        holder.sql(&format!("BEGIN; SELECT i FROM marked FOR {parent}; SAVEPOINT child; SELECT i FROM marked FOR {child}"), &[]).unwrap();
        let members = owned(&holder).1;
        assert_eq!(members.len(), 2);
        if let Some(index) = expected {
            let worker = std::thread::spawn(move || {
                waiter.sql(&format!("SELECT i FROM marked FOR {wanted}"), &[])
            });
            let wait = observed_xid_wait(&observer, pid, members[index], &worker);
            holder.sql("ROLLBACK", &[]).unwrap();
            worker.join().unwrap().unwrap();
            assert!(
                wait.is_some(),
                "parent {parent}, child {child}, request {wanted}, expected XID {}",
                members[index]
            );
        } else {
            waiter
                .sql(&format!("SELECT i FROM marked FOR {wanted} NOWAIT"), &[])
                .unwrap();
            holder.sql("ROLLBACK", &[]).unwrap();
        }
    }
}

#[rstest::rstest]
#[case::release(true)]
#[case::rollback(false)]
fn an_xid_wait_follows_subcommit_and_ends_at_subabort(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
    #[case] release: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let holder = provider.open(&directory.path().join("row_subtransaction.db"));
    holder
        .sql(
            "CREATE TABLE marked(i int); INSERT INTO marked VALUES (1),(2)",
            &[],
        )
        .unwrap();
    holder.sql("BEGIN; SAVEPOINT child; SELECT i FROM marked WHERE i=1 FOR UPDATE; SAVEPOINT unrelated; SELECT i FROM marked WHERE i=2 FOR UPDATE", &[]).unwrap();
    let ids = owned(&holder).1;
    assert_eq!(ids.len(), 3);
    let waiter = holder.new_session().unwrap();
    let observer = holder.new_session().unwrap();
    let live = || {
        ids.iter()
            .map(|&id| {
                observer
                    .row_locks
                    .transaction_in_progress(id.try_into().unwrap())
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(live(), [true, true, true]);
    let pid = waiter.backend_process_id();
    let worker = std::thread::spawn(move || {
        waiter.sql(
            "SET lock_timeout='60s'; SELECT i FROM marked WHERE i=1 FOR UPDATE",
            &[],
        )
    });
    let initial = observed_xid_wait(&observer, pid, ids[1], &worker);
    if release {
        holder.sql("RELEASE SAVEPOINT child", &[]).unwrap();
        assert_eq!(live(), [true, true, true]);
        let switched = observed_xid_wait(&observer, pid, ids[0], &worker);
        holder.sql("COMMIT", &[]).unwrap();
        worker.join().unwrap().unwrap();
        assert!(switched.is_some());
        assert_ne!(initial, switched);
    } else {
        holder.sql("ROLLBACK TO SAVEPOINT child", &[]).unwrap();
        assert_eq!(live(), [true, false, false]);
        worker.join().unwrap().unwrap();
        assert_eq!(owned(&holder).1, [ids[0]]);
        holder.sql("ROLLBACK", &[]).unwrap();
    }
    assert_eq!(live(), [false, false, false]);
    assert!(initial.is_some());
}

#[rstest::rstest]
#[case::active_child(false)]
#[case::released_child(true)]
fn shared_holders_wait_in_original_member_order(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
    #[case] released: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let first = provider.open(&directory.path().join("shared_members.db"));
    first
        .sql(
            "CREATE TABLE marked(i int); INSERT INTO marked VALUES (1),(2),(3)",
            &[],
        )
        .unwrap();
    let peer = first.new_session().unwrap();
    let waiter = first.new_session().unwrap();
    let observer = first.new_session().unwrap();
    first
        .sql("BEGIN; SELECT i FROM marked WHERE i=2 FOR SHARE", &[])
        .unwrap();
    peer.sql("BEGIN; SELECT i FROM marked WHERE i=3 FOR SHARE", &[])
        .unwrap();
    first
        .sql(
            "SAVEPOINT child; SELECT i FROM marked WHERE i=1 FOR SHARE",
            &[],
        )
        .unwrap();
    peer.sql("SELECT i FROM marked WHERE i=1 FOR SHARE", &[])
        .unwrap();
    let first_ids = owned(&first).1;
    let peer_xid = owned(&peer).1[0];
    assert!(first_ids[0] < peer_xid && peer_xid < first_ids[1]);
    if released {
        first.sql("RELEASE SAVEPOINT child", &[]).unwrap();
    }
    let pid = waiter.backend_process_id();
    let worker =
        std::thread::spawn(move || waiter.sql("SELECT i FROM marked WHERE i=1 FOR UPDATE", &[]));
    let first_wait = observed_xid_wait(&observer, pid, peer_xid, &worker);
    let blockers = observer.row_locks.blocking_pids(pid).unwrap();
    peer.sql("COMMIT", &[]).unwrap();
    let second_wait = observed_xid_wait(&observer, pid, first_ids[usize::from(!released)], &worker);
    first.sql("ROLLBACK", &[]).unwrap();
    worker.join().unwrap().unwrap();
    assert!(first_wait.is_some() && second_wait.is_some());
    assert_eq!(blockers, [peer.backend_process_id()]);
}
