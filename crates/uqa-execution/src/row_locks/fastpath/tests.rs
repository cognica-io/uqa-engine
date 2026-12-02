//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::row_locks::{LockTarget, RelationLockMode, RowLockManager};
use RelationLockMode::{AccessExclusive, AccessShare, RowExclusive, RowShare, Share};

fn grant(manager: &RowLockManager, session: u64, oid: u32, mode: RelationLockMode, mark: u32) {
    manager
        .acquire_relation(
            session,
            manager.relation_oid_key(oid),
            mode,
            mark,
            &uqa_core::CancellationToken::new(),
        )
        .unwrap();
}

fn fast(manager: &RowLockManager, pid: i32, oid: u32, mode: RelationLockMode) -> bool {
    let rows = manager
        .observed_locks()
        .unwrap()
        .into_iter()
        .filter(|lock| {
            lock.pid == pid
                && lock.target == LockTarget::RelationOid(oid)
                && lock.mode == mode
                && lock.wait_started.is_none()
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "PID {pid}, OID {oid}, mode {mode:?}");
    rows[0].fastpath
}

fn manager(durable: bool, directory: &tempfile::TempDir) -> RowLockManager {
    if durable {
        RowLockManager::for_database_file(&directory.path().join("fast-path.db"))
    } else {
        RowLockManager::new()
    }
}

#[test]
fn memory_full_group_falls_back_until_a_fast_path_release_recounts_its_slots() {
    full_group_falls_back_until_a_fast_path_release_recounts_its_slots(false);
}

#[test]
fn native_full_group_falls_back_until_a_fast_path_release_recounts_its_slots() {
    full_group_falls_back_until_a_fast_path_release_recounts_its_slots(true);
}

fn full_group_falls_back_until_a_fast_path_release_recounts_its_slots(durable: bool) {
    let directory = tempfile::tempdir().unwrap();
    let manager = manager(durable, &directory);
    let owner = manager.allocate_backend_session(751).unwrap();
    let other = manager.allocate_backend_session(752).unwrap();
    let same_group = |index: u32| 20_000 + index * 4;
    for index in 0..16 {
        grant(
            &manager,
            owner,
            same_group(index),
            AccessShare,
            u32::from(index == 15),
        );
        assert!(fast(&manager, 751, same_group(index), AccessShare));
    }
    grant(&manager, owner, same_group(16), AccessShare, 0);
    assert!(!fast(&manager, 751, same_group(16), AccessShare));
    grant(&manager, owner, same_group(0), RowShare, 0);
    assert!(!fast(&manager, 751, same_group(0), RowShare));
    grant(&manager, owner, same_group(16) + 1, AccessShare, 0);
    assert!(fast(&manager, 751, same_group(16) + 1, AccessShare));
    grant(&manager, other, same_group(16), AccessShare, 0);
    assert!(fast(&manager, 752, same_group(16), AccessShare));

    assert!(!manager
        .try_acquire_relation(
            other,
            manager.relation_oid_key(same_group(0)),
            AccessExclusive,
            0,
            &uqa_core::CancellationToken::new()
        )
        .unwrap());
    assert!(!fast(&manager, 751, same_group(0), AccessShare));
    assert!(fast(&manager, 751, same_group(1), AccessShare));
    grant(&manager, owner, same_group(17), AccessShare, 0);
    assert!(!fast(&manager, 751, same_group(17), AccessShare));
    manager.release_mark_above(owner, 0);
    grant(&manager, owner, same_group(18), AccessShare, 0);
    assert!(fast(&manager, 751, same_group(18), AccessShare));
    grant(&manager, owner, same_group(0), RowExclusive, 0);
    assert!(fast(&manager, 751, same_group(0), RowExclusive));
    manager.release_session(owner);
    manager.release_session(other);
}

#[test]
fn memory_strong_partition_blocks_new_slots_and_transfers_only_the_requested_relation() {
    strong_partition_blocks_new_slots_and_transfers_only_the_requested_relation(false);
}

#[test]
fn native_strong_partition_blocks_new_slots_and_transfers_only_the_requested_relation() {
    strong_partition_blocks_new_slots_and_transfers_only_the_requested_relation(true);
}

fn strong_partition_blocks_new_slots_and_transfers_only_the_requested_relation(durable: bool) {
    // PostgreSQL 18.4 with database OID 5 places these two pg_class OIDs in partition 967.
    let (strong, collision, control) = (16_423, 16_558, 16_384);
    let directory = tempfile::tempdir().unwrap();
    let manager = manager(durable, &directory);
    let owner = manager.allocate_backend_session(751).unwrap();
    let other = manager.allocate_backend_session(752).unwrap();
    grant(&manager, owner, collision, AccessShare, 0);
    grant(&manager, other, strong, Share, 1);
    grant(&manager, owner, collision, RowShare, 0);
    grant(&manager, owner, control, AccessShare, 0);
    assert!(fast(&manager, 751, collision, AccessShare));
    assert!(!fast(&manager, 751, collision, RowShare));
    assert!(fast(&manager, 751, control, AccessShare));
    manager.release_mark_above(other, 0);
    grant(&manager, owner, collision, RowExclusive, 0);
    assert!(fast(&manager, 751, collision, RowExclusive));
    manager.release_session(owner);
}
