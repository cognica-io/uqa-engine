//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` table-lock compatibility, combined acquisitions and savepoint ownership.

use super::*;

mod queue;

#[test]
fn enclosing_retention_preserves_only_the_requested_mode_across_savepoint_undo() {
    use RelationLockMode::{AccessExclusive, AccessShare, RowExclusive, Share};
    for already_held in [false, true] {
        let manager = RowLockManager::new();
        let table = manager.table_key("s");
        let cancel = uqa_core::CancellationToken::new();
        manager
            .acquire_relation(1, table, AccessExclusive, 1, &cancel)
            .unwrap();
        if already_held {
            manager
                .acquire_relation(1, table, RowExclusive, 1, &cancel)
                .unwrap();
        }
        manager
            .acquire_scoped_relation(1, table, RowExclusive, (1, 2), &cancel)
            .unwrap()
            .retain_at(0);
        manager.release_mark_above(1, 0);
        assert!(manager
            .try_acquire_relation(2, table, AccessShare, 0, &cancel)
            .unwrap());
        assert!(!manager
            .try_acquire_relation(2, table, Share, 0, &cancel)
            .unwrap());
        manager.release_session(1);
        assert!(manager
            .try_acquire_relation(2, table, AccessExclusive, 0, &cancel)
            .unwrap());
    }
}

#[test]
fn retained_binding_locks_keep_the_transaction_mark_and_failed_bindings_leave_it_alone() {
    use RelationLockMode::{RowExclusive, Share};
    let manager = RowLockManager::new();
    let table = manager.table_key("t");
    let cancel = uqa_core::CancellationToken::new();
    manager
        .acquire_relation(1, table, RowExclusive, 0, &cancel)
        .unwrap();
    manager
        .acquire_scoped_relation(1, table, Share, (1, 2), &cancel)
        .unwrap()
        .retain();
    assert!(!manager
        .try_acquire_relation(2, table, RowExclusive, 0, &cancel)
        .unwrap());
    assert!(manager
        .try_acquire_scoped_relation(2, table, Share, (0, 1), &cancel)
        .unwrap()
        .is_none());
    manager.release_mark_above(1, 1);
    assert!(!manager
        .try_acquire_relation(2, table, RowExclusive, 0, &cancel)
        .unwrap());
    manager.release_mark_above(1, 0);
    assert!(manager
        .try_acquire_scoped_relation(2, table, RowExclusive, (0, 1), &cancel)
        .unwrap()
        .is_some());
    assert!(!manager
        .try_acquire_relation(2, table, Share, 0, &cancel)
        .unwrap());
    manager.release_session(1);
    assert!(manager
        .try_acquire_relation(2, table, Share, 0, &cancel)
        .unwrap());
}

#[test]
fn conditional_relation_acquisition_matches_every_conflict_without_registering_waits() {
    let conflicts = [
        ".......X", "......XX", "....XXXX", "...XXXXX", "..XX.XXX", "..XXXXXX", ".XXXXXXX",
        "XXXXXXXX",
    ];
    let cancel = uqa_core::CancellationToken::new();
    for (held, expected) in RelationLockMode::ALL.into_iter().zip(conflicts) {
        let manager = RowLockManager::new();
        let table = manager.table_key("t");
        manager
            .acquire_relation(1, table, held, 0, &cancel)
            .unwrap();
        for (wanted, conflict) in RelationLockMode::ALL.into_iter().zip(expected.bytes()) {
            assert_eq!(
                manager
                    .try_acquire_relation(2, table, wanted, 0, &cancel)
                    .unwrap(),
                conflict != b'X',
                "{held:?}, {wanted:?}",
            );
            let state = manager.state.lock();
            assert!(state.waiting_relations.is_empty());
            assert!(manager.native_waits_empty());
            assert_eq!(
                state.relations[&table].len(),
                if conflict == b'X' { 1 } else { 2 }
            );
            drop(state);
            manager.release_session(2);
        }
        manager.release_session(1);
        assert!(manager
            .try_acquire_relation(2, table, RelationLockMode::AccessExclusive, 0, &cancel)
            .unwrap());
    }
}

#[test]
fn failed_conditional_upgrade_preserves_modes_marks_and_does_not_report_a_deadlock() {
    use RelationLockMode::{RowExclusive, Share};
    let manager = RowLockManager::new();
    let table = manager.table_key("t");
    let cancel = uqa_core::CancellationToken::new();
    for session in [1, 2] {
        manager
            .acquire_relation(session, table, RowExclusive, 0, &cancel)
            .unwrap();
    }
    manager.state.lock().register_relation_wait(table, 2, Share);
    assert!(!manager
        .try_acquire_relation(1, table, Share, 1, &cancel)
        .unwrap());
    {
        let state = manager.state.lock();
        assert!(state.waiting_relations.for_session(1).is_none());
        assert!(manager.native_waits_empty());
        let grant = state.relations[&table]
            .iter()
            .find(|grant| grant.session_id == 1)
            .unwrap();
        assert_eq!(grant.acquisitions.len(), 1);
        assert_eq!(grant.acquisitions[0].mode, RowExclusive);
        assert_eq!(grant.acquisitions[0].mark, 0);
    }
    manager.release_session(2);
    assert!(manager
        .try_acquire_relation(1, table, Share, 1, &cancel)
        .unwrap());
    assert!(manager
        .try_acquire_relation(1, table, RowExclusive, 2, &cancel)
        .unwrap());
    manager.release_mark_above(1, 0);
    assert!(manager
        .try_acquire_relation(2, table, RowExclusive, 0, &cancel)
        .unwrap());
    assert!(!manager
        .try_acquire_relation(2, table, Share, 0, &cancel)
        .unwrap());
    cancel.cancel();
    assert_eq!(
        manager
            .try_acquire_relation(1, table, RowExclusive, 0, &cancel)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
}

#[test]
fn releasing_a_scoped_grant_keeps_later_and_reacquired_modes() {
    use RelationLockMode::{AccessExclusive, AccessShare};
    let directory = tempfile::tempdir().unwrap();
    let cancel = uqa_core::CancellationToken::new();
    for manager in [
        RowLockManager::new(),
        RowLockManager::for_database_file(&directory.path().join("scoped.db")),
    ] {
        let first = manager.table_key("first");
        let second = manager.table_key("second");
        let guard = manager
            .acquire_scoped_relation(1, first, AccessExclusive, (0, 1), &cancel)
            .unwrap();
        manager
            .acquire_relation(1, second, AccessExclusive, 2, &cancel)
            .unwrap();
        drop(guard);
        assert!(manager
            .try_acquire_relation(2, first, AccessShare, 0, &cancel)
            .unwrap());
        assert!(!manager
            .try_acquire_relation(2, second, AccessShare, 0, &cancel)
            .unwrap());
        manager.release_session(2);
        let guard = manager
            .acquire_scoped_relation(1, first, AccessExclusive, (2, 3), &cancel)
            .unwrap();
        manager.release_mark_above(1, 2);
        manager
            .acquire_relation(1, first, AccessExclusive, 3, &cancel)
            .unwrap();
        drop(guard);
        assert!(!manager
            .try_acquire_relation(2, first, AccessShare, 0, &cancel)
            .unwrap());
        manager.release_session(1);
    }
}

#[test]
fn temporary_binding_locks_release_only_their_new_acquisition_even_on_unwind() {
    for held in [
        RelationLockMode::AccessShare,
        RelationLockMode::RowExclusive,
    ] {
        let manager = RowLockManager::new();
        let table = manager.table_key("t");
        let cancel = uqa_core::CancellationToken::new();
        manager
            .acquire_relation(1, table, held, 0, &cancel)
            .unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _binding = manager
                .acquire_scoped_relation(1, table, RelationLockMode::AccessShare, (0, 1), &cancel)
                .unwrap();
            panic!("abort relation binding");
        }));
        assert!(result.is_err());
        let state = manager.state.lock();
        let grants = &state.relations[&table];
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].acquisitions.len(), 1);
        assert_eq!(grants[0].acquisitions[0].mode, held);
    }
}

#[test]
fn cancelled_or_invalid_temporary_binding_does_not_change_existing_locks() {
    let manager = RowLockManager::new();
    let table = manager.table_key("t");
    let cancel = uqa_core::CancellationToken::new();
    manager
        .acquire_relation(1, table, RelationLockMode::RowExclusive, 0, &cancel)
        .unwrap();
    assert!(manager
        .acquire_scoped_relation(1, table, RelationLockMode::AccessShare, (1, 1), &cancel)
        .is_err());
    cancel.cancel();
    assert!(matches!(
        manager.acquire_scoped_relation(1, table, RelationLockMode::AccessShare, (0, 1), &cancel),
        Err(SQLError::Cancelled(_))
    ));
    let state = manager.state.lock();
    assert_eq!(state.relations[&table][0].acquisitions.len(), 1);
    assert_eq!(
        state.relations[&table][0].acquisitions[0].mode,
        RelationLockMode::RowExclusive
    );
}

#[test]
fn all_eight_relation_modes_match_postgresql_table_13_2() {
    // https://www.postgresql.org/docs/18/explicit-locking.html#LOCKING-TABLES
    let conflicts = [
        ".......X", "......XX", "....XXXX", "...XXXXX", "..XX.XXX", "..XXXXXX", ".XXXXXXX",
        "XXXXXXXX",
    ];
    for (left, expected) in RelationLockMode::ALL.into_iter().zip(conflicts) {
        for (right, conflict) in RelationLockMode::ALL.into_iter().zip(expected.bytes()) {
            assert_eq!(
                left.conflicts_with(right),
                conflict == b'X',
                "{left:?}, {right:?}"
            );
            let manager = RowLockManager::new();
            let table = manager.table_key("t");
            let mut state = manager.state.lock();
            assert!(matches!(
                manager.try_grant_relation(&mut state, 1, table, left, 0, false),
                RelationGrantAttempt::Granted(_)
            ));
            assert_eq!(
                matches!(
                    manager.try_grant_relation(&mut state, 2, table, right, 0, false),
                    RelationGrantAttempt::Conflict
                ),
                conflict == b'X'
            );
        }
    }
}

#[test]
fn mixed_relation_modes_retain_each_conflict_until_its_acquisition_is_released() {
    use RelationLockMode::{AccessShare, RowExclusive, Share};
    let manager = RowLockManager::new();
    let table = manager.table_key("t");
    let cancel = uqa_core::CancellationToken::new();
    manager
        .acquire_relation(1, table, RowExclusive, 0, &cancel)
        .unwrap();
    manager
        .acquire_relation(1, table, Share, 1, &cancel)
        .unwrap();
    manager
        .acquire_relation(1, table, RowExclusive, 2, &cancel)
        .unwrap();
    {
        let mut state = manager.state.lock();
        assert_eq!(state.relations[&table][0].acquisitions.len(), 2);
        for mode in [RowExclusive, Share] {
            assert!(matches!(
                manager.try_grant_relation(&mut state, 2, table, mode, 0, false),
                RelationGrantAttempt::Conflict
            ));
        }
        assert!(matches!(
            manager.try_grant_relation(&mut state, 3, table, AccessShare, 0, false),
            RelationGrantAttempt::Granted(_)
        ));
    }
    manager.release_mark_above(1, 0);
    let mut state = manager.state.lock();
    assert!(matches!(
        manager.try_grant_relation(&mut state, 2, table, Share, 0, false),
        RelationGrantAttempt::Conflict
    ));
    assert!(matches!(
        manager.try_grant_relation(&mut state, 2, table, RowExclusive, 0, false),
        RelationGrantAttempt::Granted(_)
    ));
    assert_eq!(state.relations[&table][0].acquisitions.len(), 1);
}

#[test]
fn relation_deadlock_detection_includes_every_held_mode() {
    use RelationLockMode::{RowExclusive, Share};
    let manager = RowLockManager::new();
    let first = manager.table_key("first");
    let second = manager.table_key("second");
    let cancel = uqa_core::CancellationToken::new();
    manager
        .acquire_relation(1, first, RowExclusive, 0, &cancel)
        .unwrap();
    manager
        .acquire_relation(1, first, Share, 0, &cancel)
        .unwrap();
    manager
        .acquire_relation(2, second, RowExclusive, 0, &cancel)
        .unwrap();
    let mut state = manager.state.lock();
    state.register_relation_wait(second, 1, Share);
    state.register_relation_wait(first, 2, Share);
    assert_eq!(
        state.resolve_wait(2),
        crate::row_locks::WaitResolution::Deadlock
    );
}

#[test]
fn sessions_of_one_process_never_wait_for_a_relation_whose_lock_bytes_merely_collide() {
    use RelationLockMode::{AccessExclusive, AccessShare};
    // These two exact names have the same 20-bit hash in the former byte mapping.
    let (held_name, requested_name) = ("public.collision_3158", "public.collision_7316");
    assert_eq!(
        super::super::cross_process::table_hash(held_name.as_bytes()) % (1 << 20),
        super::super::cross_process::table_hash(requested_name.as_bytes()) % (1 << 20)
    );
    let directory = tempfile::tempdir().unwrap();
    let manager = RowLockManager::for_database_file(&directory.path().join("collisions.db"));
    assert!(manager.has_cross_process_coordination());
    let held = manager.table_key(held_name);
    let requested = manager.table_key(requested_name);
    let cancel = uqa_core::CancellationToken::new();
    // A session idle in its transaction holds one table; another session of the process locks the other table at once.
    manager
        .acquire_relation(1, held, AccessShare, 0, &cancel)
        .unwrap();
    assert!(manager
        .try_acquire_relation(2, requested, AccessExclusive, 0, &cancel)
        .unwrap());
    // The table the first session holds still conflicts by its exact identity.
    assert!(!manager
        .try_acquire_relation(3, held, AccessExclusive, 0, &cancel)
        .unwrap());
    manager.release_session(2);
    manager.release_session(1);
    assert!(manager
        .try_acquire_relation(3, held, AccessExclusive, 0, &cancel)
        .unwrap());
    manager.release_session(3);
}
