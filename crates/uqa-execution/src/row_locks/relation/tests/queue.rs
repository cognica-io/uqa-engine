//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::{RelationLockMode::*, RowLockManager};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use uqa_core::CancellationToken;

#[test]
fn memory_reader_waits_behind_an_exclusive_request() {
    check_wait_order(&RowLockManager::new());
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[test]
fn durable_reader_waits_behind_an_exclusive_request() {
    let directory = tempfile::tempdir().unwrap();
    check_wait_order(&RowLockManager::for_database_file(
        &directory.path().join("queue.db"),
    ));
}

fn wait_for_request(manager: &RowLockManager, session: u64, table: u64, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    while !manager.waiting_for_relation(session, table) && Instant::now() < until {
        std::thread::yield_now();
    }
    manager.waiting_for_relation(session, table)
}

fn check_wait_order(manager: &RowLockManager) {
    let table = manager.table_key("public.lock_reference");
    let holder = manager.allocate_session();
    let exclusive = manager.allocate_session();
    let reader = manager.allocate_session();
    let cancel = CancellationToken::new();
    manager
        .acquire_relation(holder, table, AccessShare, 0, &cancel)
        .unwrap();
    let (acquired, granted) = mpsc::channel();
    let (release, finishing) = mpsc::channel();
    let timeout = Duration::from_secs(10);
    let (registered, early_reader, repeated, upgrade, while_held) = std::thread::scope(|threads| {
        let worker_cancel = &cancel;
        threads.spawn(move || {
            manager
                .acquire_relation(exclusive, table, AccessExclusive, 0, worker_cancel)
                .unwrap();
            acquired.send(()).unwrap();
            finishing.recv_timeout(timeout).unwrap();
            manager.release_session(exclusive);
        });
        let registered = wait_for_request(manager, exclusive, table, timeout);
        let early_reader = manager
            .try_acquire_relation(reader, table, AccessShare, 0, &cancel)
            .unwrap();
        manager.release_session(reader);
        let repeated = manager
            .try_acquire_relation(holder, table, AccessShare, 0, &cancel)
            .unwrap();
        let upgrade = manager
            .try_acquire_relation(holder, table, RowShare, 0, &cancel)
            .unwrap();
        manager.release_session(holder);
        granted.recv_timeout(timeout).unwrap();
        let while_held = manager
            .try_acquire_relation(reader, table, AccessShare, 0, &cancel)
            .unwrap();
        release.send(()).unwrap();
        (registered, early_reader, repeated, upgrade, while_held)
    });
    assert!(registered);
    assert!(
        !early_reader,
        "a later reader passed the queued exclusive request"
    );
    assert!(repeated && upgrade);
    assert!(!while_held);
    assert!(manager
        .try_acquire_relation(reader, table, AccessShare, 0, &cancel)
        .unwrap());
    manager.release_session(reader);
}

#[test]
fn memory_waiters_reorder_when_the_queue_closes_a_deadlock_cycle() {
    check_soft_cycle(&RowLockManager::new());
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[test]
fn durable_waiters_reorder_when_the_queue_closes_a_deadlock_cycle() {
    let directory = tempfile::tempdir().unwrap();
    check_soft_cycle(&RowLockManager::for_database_file(
        &directory.path().join("soft-cycle.db"),
    ));
}

fn check_soft_cycle(manager: &RowLockManager) {
    let first = manager.table_key("public.first");
    let second = manager.table_key("public.second");
    let owner = manager.allocate_backend_session(101).unwrap();
    let exclusive = manager.allocate_backend_session(102).unwrap();
    let reader = manager.allocate_backend_session(103).unwrap();
    let cancel = CancellationToken::new();
    let timeout = Duration::from_secs(10);
    cancel.set_lock_timeout(Some(timeout));
    manager
        .acquire_relation(owner, first, AccessShare, 0, &cancel)
        .unwrap();
    manager
        .acquire_relation(reader, second, AccessExclusive, 0, &cancel)
        .unwrap();

    // The reader waits behind the exclusive request. When the owner needs the reader's second relation, only moving the reader forward lets all three transactions finish.
    std::thread::scope(|threads| {
        let exclusive_worker = threads.spawn(|| {
            let result = manager.acquire_relation(exclusive, first, AccessExclusive, 0, &cancel);
            manager.release_session(exclusive);
            result
        });
        let exclusive_waited = wait_for_request(manager, exclusive, first, timeout);
        let reader_worker = threads.spawn(|| {
            let result = manager.acquire_relation(reader, first, AccessShare, 0, &cancel);
            manager.release_session(reader);
            result
        });
        let reader_waited = wait_for_request(manager, reader, first, timeout);
        let holder_blockers = manager.blocking_pids(101).unwrap();
        let exclusive_blockers = manager.blocking_pids(102).unwrap();
        let reader_blockers = manager.blocking_pids(103).unwrap();
        let owner_result = manager.acquire_relation(owner, second, AccessShare, 0, &cancel);
        manager.release_session(owner);
        reader_worker.join().unwrap().unwrap();
        exclusive_worker.join().unwrap().unwrap();
        owner_result.unwrap();
        assert!(exclusive_waited && reader_waited);
        assert!(holder_blockers.is_empty());
        assert_eq!(exclusive_blockers, [101]);
        assert_eq!(reader_blockers, [102]);
    });
    assert!(manager.blocking_pids(102).unwrap().is_empty());
    assert!(manager.blocking_pids(103).unwrap().is_empty());
}
