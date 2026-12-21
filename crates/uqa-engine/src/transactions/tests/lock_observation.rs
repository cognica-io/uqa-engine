//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction-ID and virtual-transaction lock lifetimes at SQL execution boundaries.

use crate::tests::providers::Provider;
use crate::{row_locks::TransactionLockId, Engine};

mod relation_tags;
mod row_members;

fn owned(engine: &Engine) -> (Vec<TransactionLockId>, Vec<u32>) {
    owned_by(engine, engine.backend_process_id())
}

fn owned_by(engine: &Engine, backend_pid: i32) -> (Vec<TransactionLockId>, Vec<u32>) {
    let mut virtual_ids = Vec::new();
    let mut assigned = Vec::new();
    for (pid, lock) in engine.row_locks.transaction_locks().unwrap() {
        if pid == backend_pid {
            match lock {
                TransactionLockId::Virtual(_) => virtual_ids.push(lock),
                TransactionLockId::Assigned(xid) => assigned.push(xid),
            }
        }
    }
    assigned.sort_unstable();
    (virtual_ids, assigned)
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn transaction_and_savepoint_release_their_own_lock_identities(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let owner = provider.open(&directory.path().join("observed.db"));
    let sql = |s: &str| owner.sql(s, &[]).unwrap();
    sql("CREATE TABLE observed_tuple(id integer PRIMARY KEY, value integer); INSERT INTO observed_tuple VALUES (1,1),(2,2)");
    assert_eq!(owned(&owner), (vec![], vec![]));
    sql("BEGIN");
    let (top, ids) = owned(&owner);
    assert_eq!(top.len(), 1);
    assert!(ids.is_empty());
    sql("SELECT * FROM observed_tuple WHERE id=3 FOR UPDATE");
    assert_eq!(owned(&owner), (top.clone(), vec![]));
    sql("SAVEPOINT outer_mark; SELECT * FROM observed_tuple WHERE id=1 FOR UPDATE");
    let (active, outer) = owned(&owner);
    assert_eq!(active, top);
    assert_eq!(outer.len(), 2);
    sql("SAVEPOINT inner_mark; UPDATE observed_tuple SET value=3 WHERE id=2");
    let (active, nested) = owned(&owner);
    assert_eq!(active, top);
    assert_eq!(nested.len(), 3);
    assert!(outer.iter().all(|id| nested.contains(id)));
    sql("ROLLBACK TO inner_mark");
    assert_eq!(owned(&owner), (top.clone(), outer.clone()));
    sql("RELEASE SAVEPOINT outer_mark");
    let (active, committed) = owned(&owner);
    assert_eq!(active, top);
    assert_eq!(committed, [outer[0]]);
    sql("SAVEPOINT failed_mark; UPDATE observed_tuple SET value=5 WHERE id=2");
    assert_eq!(owned(&owner).1.len(), 2);
    let error = owner.sql("SELECT 1/0", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"));
    assert_eq!(owned(&owner), (top.clone(), committed));
    sql("ROLLBACK TO failed_mark; COMMIT");
    assert_eq!(owned(&owner), (vec![], vec![]));
    sql("BEGIN; SELECT * FROM observed_tuple WHERE id=2 FOR KEY SHARE");
    let (next, ids) = owned(&owner);
    assert_eq!(next.len(), 1);
    assert_ne!(next, top);
    assert_eq!(ids.len(), 1);
    assert_eq!(
        owner.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
        Some("22012")
    );
    assert_eq!(owned(&owner), (vec![], vec![]));
    sql("ROLLBACK");
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_row_mark_assigns_an_xid_only_after_the_wait_succeeds(#[case] provider: Provider) {
    use crate::tests::waits::LockWait;

    let directory = tempfile::tempdir().unwrap();
    let holder = provider.open(&directory.path().join("row_mark.db"));
    let waiter = holder.new_session().unwrap();
    let observer = holder.new_session().unwrap();
    holder
        .sql(
            "CREATE TABLE mark_target(i int); INSERT INTO mark_target VALUES (1)",
            &[],
        )
        .unwrap();
    holder
        .sql("BEGIN; SELECT i FROM mark_target FOR UPDATE", &[])
        .unwrap();
    waiter
        .sql(
            "BEGIN; SAVEPOINT mark; SELECT i FROM mark_target FOR UPDATE SKIP LOCKED",
            &[],
        )
        .unwrap();
    let pid = waiter.backend_process_id();
    let before = owned_by(&observer, pid);
    assert_eq!(before.0.len(), 1);
    assert!(before.1.is_empty());

    let wait = LockWait::between(&observer, &waiter, &holder);
    let worker = std::thread::spawn(move || {
        waiter
            .sql("SELECT i FROM mark_target FOR UPDATE", &[])
            .unwrap();
        let granted = owned(&waiter);
        waiter.sql("ROLLBACK", &[]).unwrap();
        granted
    });
    let blocked = wait.observed(&worker);
    let waiting = owned_by(&observer, pid);
    holder.sql("COMMIT", &[]).unwrap();
    let granted = worker.join().unwrap();
    assert!(blocked);
    assert_eq!(waiting, before);
    assert_eq!(granted.0, before.0);
    assert_eq!(granted.1.len(), 2);
    assert_eq!(owned_by(&observer, pid), (vec![], vec![]));
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn conflicting_waiters_queue_at_the_stored_tuple_version(
    #[case] provider: Provider,
    #[values(false, true)] updated: bool,
    #[values(false, true)] active_update: bool,
) {
    use crate::tests::waits::LockWait;
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let holder = provider.open(&directory.path().join("tuple_queue.db"));
    holder
        .sql(
            "CREATE TABLE tuple_queue_target(v integer); INSERT INTO tuple_queue_target VALUES (1)",
            &[],
        )
        .unwrap();
    if updated {
        holder
            .sql("UPDATE tuple_queue_target SET v=2", &[])
            .unwrap();
    }
    let first = holder.new_session().unwrap();
    let next = holder.new_session().unwrap();
    let observer = holder.new_session().unwrap();
    let first_pid = first.backend_process_id();
    let next_pid = next.backend_process_id();
    let first_wait = LockWait::between(&observer, &first, &holder);
    let next_wait = LockWait::between(&observer, &next, &first);
    let mark = if active_update {
        "BEGIN; UPDATE tuple_queue_target SET v=v+1"
    } else {
        "BEGIN; SELECT v FROM tuple_queue_target FOR UPDATE"
    };
    holder.sql(mark, &[]).unwrap();
    let holder_xid = owned(&holder).1[0];
    let first_worker = std::thread::spawn(move || {
        first.sql(
            "BEGIN; SELECT v FROM tuple_queue_target FOR UPDATE; COMMIT",
            &[],
        )
    });
    let first_blocked = first_wait.observed(&first_worker);
    let next_worker = std::thread::spawn(move || {
        next.sql(
            "BEGIN; SELECT v FROM tuple_queue_target FOR SHARE; COMMIT",
            &[],
        )
    });
    let next_blocked = next_wait.observed(&next_worker);
    let sql = "SELECT pid, mode, granted, page, tuple, fastpath, waitstart IS NOT NULL AS waiting FROM pg_locks WHERE locktype='tuple' AND relation='tuple_queue_target'::regclass ORDER BY granted DESC";
    let held = observer.sql(sql, &[]);
    let transaction_wait = observer.sql(
        "SELECT pid, transactionid, mode, fastpath, waitstart IS NOT NULL AS waiting FROM pg_locks WHERE locktype='transactionid' AND NOT granted",
        &[],
    );
    holder.sql("COMMIT", &[]).unwrap();
    first_worker.join().unwrap().unwrap();
    next_worker.join().unwrap().unwrap();
    assert!(first_blocked && next_blocked);
    let waiting = transaction_wait.unwrap().rows;
    assert_eq!(
        waiting.len(),
        1,
        "the admitted waiter waits on the row marker's transaction"
    );
    assert_eq!(waiting[0]["pid"], Value::Int(i64::from(first_pid)));
    assert_eq!(
        waiting[0]["transactionid"],
        Value::Int(i64::from(holder_xid))
    );
    assert_eq!(waiting[0]["mode"], Value::Str("ShareLock".into()));
    assert_eq!(waiting[0]["fastpath"], Value::Bool(false));
    assert_eq!(waiting[0]["waiting"], Value::Bool(true));
    let held = held.unwrap().rows;
    assert_eq!(held.len(), 2, "{held:?}");
    for (row, (pid, mode, granted)) in held.iter().zip([
        (first_pid, "AccessExclusiveLock", true),
        (next_pid, "RowShareLock", false),
    ]) {
        assert_eq!(row["pid"], Value::Int(i64::from(pid)));
        assert_eq!(row["mode"], Value::Str(mode.into()));
        assert_eq!(row["granted"], Value::Bool(granted));
        assert_eq!(row["page"], Value::Int(0));
        assert_eq!(row["tuple"], Value::Int(if updated { 2 } else { 1 }));
        assert_eq!(row["fastpath"], Value::Bool(false));
        assert_eq!(row["waiting"], Value::Bool(!granted));
    }
    assert!(observer.sql(sql, &[]).unwrap().rows.is_empty());
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_row_holder_upgrades_while_an_incompatible_newcomer_holds_the_tuple_lock(
    #[case] provider: Provider,
) {
    use crate::tests::waits::LockWait;
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let other = provider.open(&directory.path().join("tuple_upgrade.db"));
    other
        .sql(
            "CREATE TABLE tuple_upgrade(v integer); INSERT INTO tuple_upgrade VALUES (1)",
            &[],
        )
        .unwrap();
    let holder = other.new_session().unwrap();
    let newcomer = other.new_session().unwrap();
    let observer = other.new_session().unwrap();
    let newcomer_pid = newcomer.backend_process_id();
    let new_wait = LockWait::between(&observer, &newcomer, &holder);
    let upgrade_wait = LockWait::between(&observer, &holder, &other);
    let holder_pid = holder.backend_process_id();
    for waiter in [&holder, &newcomer] {
        waiter.sql("SET lock_timeout = '60s'", &[]).unwrap();
    }
    for owner in [&holder, &other] {
        owner
            .sql("BEGIN; SELECT v FROM tuple_upgrade FOR SHARE", &[])
            .unwrap();
    }
    let holder_xid = owned(&holder).1[0];
    let other_xid = owned(&other).1[0];
    let new_worker = std::thread::spawn(move || {
        newcomer.sql("BEGIN; SELECT v FROM tuple_upgrade FOR UPDATE; COMMIT", &[])
    });
    let queued = new_wait.observed(&new_worker);
    let upgrade_worker = std::thread::spawn(move || {
        holder.sql("SELECT v FROM tuple_upgrade FOR UPDATE; COMMIT", &[])
    });
    let upgrading = upgrade_wait.observed(&upgrade_worker);
    let newcomer_wait =
        row_members::observed_xid_wait(&observer, newcomer_pid, holder_xid, &new_worker);
    let holder_wait =
        row_members::observed_xid_wait(&observer, holder_pid, other_xid, &upgrade_worker);
    let locks = observer.sql("SELECT pid, mode, granted FROM pg_locks WHERE locktype='tuple' AND relation='tuple_upgrade'::regclass", &[]);
    other.sql("COMMIT", &[]).unwrap();
    upgrade_worker.join().unwrap().unwrap();
    new_worker.join().unwrap().unwrap();
    assert!(queued && upgrading);
    assert!(newcomer_wait.is_some() && holder_wait.is_some());
    let rows = locks.unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["pid"], Value::Int(i64::from(newcomer_pid)));
    assert_eq!(rows[0]["mode"], Value::Str("AccessExclusiveLock".into()));
    assert_eq!(rows[0]["granted"], Value::Bool(true));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_subtransaction_assigns_an_xid_only_for_a_stronger_row_mark(
    #[case] provider: Provider,
    #[values(false, true)] catalog: bool,
    #[values(0, 1, 2, 3)] held: usize,
) {
    const STRENGTHS: [&str; 4] = ["KEY SHARE", "SHARE", "NO KEY UPDATE", "UPDATE"];
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("mark_strength.db"));
    let row = if catalog {
        "SELECT oid FROM pg_catalog.pg_tablespace WHERE spcname='pg_default'"
    } else {
        engine
            .sql(
                "CREATE TABLE mark_strength(i integer); INSERT INTO mark_strength VALUES (1)",
                &[],
            )
            .unwrap();
        "SELECT i FROM mark_strength WHERE i=1"
    };
    for (wanted, mode) in STRENGTHS.iter().enumerate() {
        engine
            .sql(
                &format!("BEGIN; {row} FOR {}; SAVEPOINT inner_mark", STRENGTHS[held]),
                &[],
            )
            .unwrap();
        assert_eq!(owned(&engine).1.len(), 1);
        engine.sql(&format!("{row} FOR {mode}"), &[]).unwrap();
        let assigned = owned(&engine).1;
        assert_eq!(
            assigned.len(),
            1 + usize::from(wanted > held),
            "{} followed by {mode}",
            STRENGTHS[held]
        );
        engine.sql("ROLLBACK", &[]).unwrap();
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn deleting_a_row_locked_by_the_parent_assigns_a_subtransaction_id(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("deletion.db"));
    let sql = |statement| engine.sql(statement, &[]).unwrap();
    sql("CREATE TABLE delete_target(i integer); INSERT INTO delete_target VALUES (1)");
    sql("BEGIN; SELECT i FROM delete_target FOR UPDATE; SAVEPOINT before_delete");
    let parent = owned(&engine);
    assert_eq!(parent.1.len(), 1);
    sql("DELETE FROM delete_target WHERE i = 2");
    assert_eq!(owned(&engine), parent);
    sql("DELETE FROM delete_target WHERE i = 1");
    let deleted = owned(&engine);
    assert_eq!(deleted.0, parent.0);
    assert_eq!(deleted.1.len(), 2);
    assert!(deleted.1.contains(&parent.1[0]));
    sql("ROLLBACK TO before_delete");
    assert_eq!(owned(&engine), parent);
    let restored = sql("SELECT i FROM delete_target");
    assert_eq!(super::integer_column(&restored, "i"), [1]);
    sql("COMMIT");
    assert_eq!(owned(&engine), (vec![], vec![]));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn transaction_age_reuses_the_first_observation_across_savepoints(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let owner = provider.open(&directory.path().join("transaction_age.db"));
    let sql = |q: &str| owner.sql(q, &[]).unwrap();
    sql("CREATE TABLE changes(id integer); BEGIN");
    let age = || sql("SELECT age('3'::xid) AS elapsed").rows[0]["elapsed"].clone();
    let first = age();
    assert!(owned(&owner).1.is_empty());
    let next = owner.row_locks.allocate_transaction_xid().unwrap();
    let expected = next.wrapping_sub(uqa_sql::catalog::type_metadata::FIRST_TRANSACTION_XID);
    assert_eq!(
        first,
        uqa_core::Value::Int(i64::from(expected.cast_signed()))
    );
    sql("SAVEPOINT s; INSERT INTO changes VALUES(1)");
    assert_eq!(age(), first);
    sql("ROLLBACK TO SAVEPOINT s");
    assert_eq!(age(), first);
    sql("ROLLBACK");
    assert_ne!(age(), first);
    assert_eq!(owned(&owner), (vec![], vec![]));
}
