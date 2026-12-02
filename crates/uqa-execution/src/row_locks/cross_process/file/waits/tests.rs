//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation generations exclude stale metadata when native slots are reused.

use super::*;
use crate::row_locks::cross_process::{relation_mode_claim, relation_wait_claim};
use crate::row_locks::{RelationLockMode, WaitResolution};

#[test]
fn row_waits_with_identical_descriptors_follow_only_the_exact_identity() {
    use crate::row_locks::cross_process::{row_claim, ClaimIdentity, RowByte};
    let directory = tempfile::tempdir().unwrap();
    let coordinator = FileLockCoordinator::open(&directory.path().join("row_waits.db")).unwrap();
    let first = row_claim(
        ClaimIdentity::Relation {
            generation: 1,
            doc_id: 1,
        },
        RowByte::Row,
        true,
    );
    let second = row_claim(
        ClaimIdentity::Relation {
            generation: 1,
            doc_id: 2,
        },
        RowByte::Row,
        true,
    );
    assert_eq!(first.offset, second.offset);
    assert_ne!(first.row, second.row);
    coordinator.try_claim(1, &[first]).unwrap().unwrap();
    coordinator.try_claim(2, &[second]).unwrap().unwrap();
    assert!(!coordinator.wait_cycle_reaches_session(1, second).unwrap());
    coordinator.register_wait(2, first).unwrap();
    assert_eq!(
        coordinator.wait_of(std::process::id(), 2).unwrap(),
        Some((first, 0))
    );
    // A second detector can run before the first victim returns to SQL and rolls back its held lock.
    coordinator.register_wait(1, second).unwrap();
    assert_eq!(
        coordinator.resolve_native_wait(1).unwrap(),
        WaitResolution::Deadlock
    );
    assert_eq!(
        coordinator.resolve_native_wait(2).unwrap(),
        WaitResolution::Waiting
    );
    assert_eq!(coordinator.wait_of(std::process::id(), 1).unwrap(), None);
    coordinator.release(1, &[first]);
    assert!(!coordinator.wait_cycle_reaches_session(1, second).unwrap());
    coordinator.clear_wait(2).unwrap();
    coordinator.release(2, &[second]);
}

#[test]
fn holder_metadata_preserves_the_full_generation_and_access_mode() {
    for generation in [0, 1, 256, i64::MAX as u64] {
        for write in [false, true] {
            let holder = HolderSlot {
                pid: 23,
                session: 51,
                offset: 1024,
                write,
                generation,
            };
            let decoded = HolderSlot::decode(&holder.encode()).unwrap();
            assert_eq!(
                (
                    decoded.pid,
                    decoded.session,
                    decoded.offset,
                    decoded.write,
                    decoded.generation
                ),
                (23, 51, 1024, write, generation)
            );
        }
    }
}

#[test]
fn reused_identity_slots_exclude_stale_holders_and_waiters_even_with_a_live_pid() {
    let directory = tempfile::tempdir().unwrap();
    let coordinator = FileLockCoordinator::open(&directory.path().join("generations.db")).unwrap();
    let cancel = uqa_core::CancellationToken::new();
    let first = coordinator.pin_relation(b"first", &cancel).unwrap();
    let wait = relation_wait_claim(first.slot(), RelationLockMode::AccessExclusive);
    let generation = coordinator
        .current_relation_generation(wait.offset)
        .unwrap();
    let holder = HolderSlot {
        pid: std::process::id(),
        session: 17,
        offset: relation_mode_claim(first.slot(), RelationLockMode::AccessExclusive, false).offset,
        write: false,
        generation,
    };
    let owner = crate::row_locks::cross_process::row_claim(
        crate::row_locks::cross_process::ClaimIdentity::RelationMode {
            generation,
            mode: RelationLockMode::AccessExclusive,
        },
        crate::row_locks::cross_process::RowByte::Row,
        false,
    );
    coordinator
        .try_claim(holder.session, &[owner])
        .unwrap()
        .unwrap();
    coordinator.register_wait(holder.session, wait).unwrap();
    assert_eq!(
        coordinator
            .mapped_holders(wait_blocking_claims(wait), generation)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        coordinator.wait_of(holder.pid, holder.session).unwrap(),
        Some((wait, generation))
    );
    drop(first);
    let second = coordinator.pin_relation(b"second", &cancel).unwrap();
    assert_eq!(
        relation_wait_claim(second.slot(), RelationLockMode::AccessExclusive),
        wait
    );
    let current = coordinator
        .current_relation_generation(wait.offset)
        .unwrap();
    assert_ne!(current, generation);
    assert!(coordinator
        .mapped_holders(wait_blocking_claims(wait), current)
        .unwrap()
        .is_empty());
    assert!(coordinator
        .wait_of(holder.pid, holder.session)
        .unwrap()
        .is_none());
    coordinator
        .try_slot_claim(41, second.slot(), RelationLockMode::AccessExclusive)
        .unwrap()
        .unwrap();
    assert_eq!(
        coordinator
            .local_holders_conflicting(wait, generation)
            .len(),
        0
    );
    assert_eq!(
        coordinator.local_holders_conflicting(wait, current),
        vec![41]
    );
    coordinator.release(
        41,
        &[relation_mode_claim(
            second.slot(),
            RelationLockMode::AccessExclusive,
            false,
        )],
    );
}

#[test]
fn a_cold_registry_epoch_recovers_corruption_and_retires_all_waits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("epoch.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    let cancel = uqa_core::CancellationToken::new();
    let identity = coordinator.pin_relation(b"old identity", &cancel).unwrap();
    let claim = relation_wait_claim(identity.slot(), RelationLockMode::AccessExclusive);
    let generation = coordinator
        .current_relation_generation(claim.offset)
        .unwrap();
    for (index, offset, generation) in [(0, claim.offset, generation), (1, 10_000, 0)] {
        let holder = HolderSlot {
            pid: std::process::id(),
            session: 17,
            offset,
            write: true,
            generation,
        };
        coordinator.write_holder_slot(index, Some(&holder));
        coordinator
            .register_wait(
                17 + index,
                ByteClaim {
                    offset,
                    write: true,
                    row: None,
                },
            )
            .unwrap();
        assert!(coordinator
            .wait_of(holder.pid, 17 + index)
            .unwrap()
            .is_some());
    }
    drop(identity);
    let registry = coordinator.relation_path.clone();
    drop(coordinator);
    // Simulate a host failure in disposable coordination metadata, with no surviving native attachment owner.
    std::fs::write(registry, b"corrupt registry").unwrap();
    let reopened = FileLockCoordinator::open(&path).unwrap();
    let identity = reopened.pin_relation(b"new identity", &cancel).unwrap();
    assert_eq!(reopened.current_relation_generation(claim.offset), Some(1));
    assert_eq!(identity.slot(), 0);
    assert!(reopened.read_holder_slot(0).is_none());
    assert!(reopened.wait_of(std::process::id(), 17).unwrap().is_none());
    assert_eq!(reopened.read_holder_slot(1).unwrap().offset, 10_000);
    assert!(reopened.wait_of(std::process::id(), 18).unwrap().is_none());
}

#[test]
fn every_live_waiter_remains_observable_until_it_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let coordinator = FileLockCoordinator::open(&directory.path().join("many-waits.db")).unwrap();
    let pid = std::process::id();
    let claim = super::super::super::change_gate_claim(true);
    let sessions = 1..=300;
    for session in sessions.clone() {
        coordinator.register_wait(session, claim).unwrap();
    }
    let visible = sessions
        .clone()
        .filter(|session| coordinator.wait_of(pid, *session).unwrap() == Some((claim, 0)))
        .count();
    assert_eq!(visible, sessions.clone().count());
    for session in sessions.clone().step_by(2) {
        coordinator.clear_wait(session).unwrap();
    }
    for session in sessions {
        assert_eq!(
            coordinator.wait_of(pid, session).unwrap(),
            (session % 2 == 0).then_some((claim, 0))
        );
    }
}

#[test]
fn a_wait_keeps_its_start_across_probes_and_reuses_only_its_session_record() {
    let directory = tempfile::tempdir().unwrap();
    let coordinator = FileLockCoordinator::open(&directory.path().join("start.db")).unwrap();
    let session = u64::MAX;
    coordinator.register_backend(session, 1234).unwrap();
    let shared = super::super::super::change_gate_claim(false);
    let exclusive = super::super::super::change_gate_claim(true);
    let record = || -> (i64, i64) {
        coordinator
            .state
            .lock()
            .relation_identities
            .connection()
            .query_row(
                "SELECT id, started FROM lock_waits WHERE session=?1",
                [session.cast_signed()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    coordinator.register_wait(session, shared).unwrap();
    let first = record();
    assert!(first.1 > 0);
    coordinator.register_wait(session, shared).unwrap();
    coordinator.register_wait(session, exclusive).unwrap();
    assert_eq!(record(), first);
    assert_eq!(
        coordinator.wait_of(std::process::id(), session).unwrap(),
        Some((exclusive, 0))
    );
    coordinator.clear_wait(session).unwrap();
    assert!(coordinator
        .wait_of(std::process::id(), session)
        .unwrap()
        .is_none());
    coordinator
        .state
        .lock()
        .relation_identities
        .connection()
        .execute("UPDATE lock_waits SET started=-1 WHERE id=?1", [first.0])
        .unwrap();
    coordinator.register_wait(session, shared).unwrap();
    let second = record();
    assert_eq!(second.0, first.0);
    assert!(second.1 > 0);
    coordinator.clear_wait(session).unwrap();
    coordinator.unregister_backend(session).unwrap();
    let count: i64 = coordinator
        .state
        .lock()
        .relation_identities
        .connection()
        .query_row("SELECT count(*) FROM lock_waits", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}
