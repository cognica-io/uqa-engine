//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn fresh_memory_manager_preserves_catalog_position_with_independent_session_and_transaction_history(
) {
    use crate::catalog::identity::CatalogOidCounter;
    let counter = CatalogOidCounter::from_position(Some(u64::from(u32::MAX))).unwrap();
    let manager = RowLockManager::with_catalog_oids(counter);
    assert_eq!(manager.allocate_session(), 1);
    assert_eq!(manager.allocate_transaction_xid().unwrap(), 3);
    assert_eq!(
        manager
            .catalog_oids()
            .next_oid(None, || panic!("admitted counter is initialized"))
            .unwrap(),
        crate::catalog::identity::FIRST_NORMAL_OBJECT_ID
    );
    assert!(manager.state.lock().rows.is_empty());
    assert!(manager.state.lock().changes.is_empty());
    let other = RowLockManager::with_catalog_oids(
        CatalogOidCounter::from_position(Some(u64::MAX)).unwrap(),
    );
    assert!(other
        .catalog_oids()
        .next_oid(None, || panic!("exhausted counter is initialized"))
        .is_err());
    assert_eq!(other.allocate_session(), 1);
    assert_eq!(other.allocate_transaction_xid().unwrap(), 3);
}

fn assert_granted(result: Result<LockAcquire, SQLError>) {
    assert!(matches!(result.unwrap(), LockAcquire::Granted { .. }));
}

fn wait_until_registered(manager: &RowLockManager, session_id: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if manager.state.lock().waiting.contains_key(&session_id) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "row-lock waiter was not registered"
        );
        std::thread::yield_now();
    }
}

#[test]
fn command_grants_survive_their_transactions_and_release_with_the_outer_guard() {
    let manager = RowLockManager::new();
    let table = manager.table_key("public.heap");
    let mode = RelationLockMode::ShareUpdateExclusive;
    let cancel = uqa_core::CancellationToken::new();
    let acquire = || {
        manager
            .acquire_scoped_relation(1, table, mode, (1, 2), &cancel)
            .unwrap()
    };
    let peer = || {
        manager
            .try_acquire_relation(2, table, mode, 1, &cancel)
            .unwrap()
    };
    acquire().retain();
    let command = acquire().across_transactions();
    drop(acquire().across_transactions());
    manager.release_mark_above(1, 0);
    manager.release_transaction(1);
    assert!(!peer());
    acquire().retain();
    manager.release_transaction(1);
    assert!(!peer());
    drop(command);
    assert!(peer());
    manager.release_session(2);
    let command = acquire().across_transactions();
    manager.release_session(1);
    assert!(peer());
    drop(command);
    assert!(manager
        .try_acquire_relation(1, table, mode, 1, &cancel)
        .is_ok_and(|grant| !grant));
}

#[test]
fn index_incarnations_keep_stable_locks_and_release_at_savepoints() {
    let manager = RowLockManager::new();
    let peer = RowLockManager::new();
    let table = manager.table_key("public.idx");
    let index = manager.index_key([1; 16]);
    let replacement = manager.index_key([2; 16]);
    let peer_index = peer.index_key([1; 16]);
    assert_eq!(
        manager.relation_bytes(index),
        peer.relation_bytes(peer_index)
    );
    assert_ne!(manager.relation_bytes(index), manager.relation_bytes(table));
    assert_ne!(
        manager.relation_bytes(index),
        manager.relation_bytes(replacement)
    );
    let cancel = uqa_core::CancellationToken::new();
    assert!(manager
        .try_acquire_relation(1, index, RelationLockMode::ShareUpdateExclusive, 1, &cancel)
        .unwrap());
    assert!(!manager
        .try_acquire_relation(2, index, RelationLockMode::ShareUpdateExclusive, 1, &cancel)
        .unwrap());
    assert!(manager
        .try_acquire_relation(
            2,
            replacement,
            RelationLockMode::AccessExclusive,
            1,
            &cancel
        )
        .unwrap());
    assert!(manager
        .try_acquire_relation(2, table, RelationLockMode::AccessExclusive, 1, &cancel)
        .unwrap());
    manager.release_mark_above(1, 0);
    assert!(manager
        .try_acquire_relation(2, index, RelationLockMode::AccessExclusive, 1, &cancel)
        .unwrap());
}

#[test]
fn scoring_parameter_names_have_stable_independent_transaction_lock_identities() {
    let manager = RowLockManager::new();
    let peer = RowLockManager::new();
    let sql_table = manager.table_key("docs.body");
    let signal = manager.scoring_parameters_key("docs.body");
    let other = manager.scoring_parameters_key("docs.title");
    // A different local registration order must not change cross-process ownership.
    let peer_signal = peer.scoring_parameters_key("docs.body");
    peer.table_key("docs.body");
    assert_eq!(
        manager.relation_bytes(signal),
        peer.relation_bytes(peer_signal)
    );
    assert_ne!(
        manager.relation_bytes(signal),
        manager.relation_bytes(sql_table)
    );
    let first = manager.allocate_session();
    let second = manager.allocate_session();
    let cancel = uqa_core::CancellationToken::new();
    let acquire = |session_id, table| {
        manager.acquire(&LockRequest {
            session_id,
            key: RowLockKey { table, doc_id: 0 },
            strength: LockStrength::ForUpdate,
            mark: 1,
            wait: uqa_sql::ast::LockWait::NoWait,
            cancel: &cancel,
            relation: "docs.body",
        })
    };
    assert_granted(acquire(first, signal));
    assert_eq!(
        acquire(second, signal).unwrap_err().sqlstate(),
        Some("55P03")
    );
    assert_granted(acquire(second, other));
    assert_granted(acquire(second, sql_table));
    manager.release_mark_above(first, 0);
    assert_granted(acquire(second, signal));
}

#[test]
fn postgresql_tuple_lock_conflicts_match_strength_matrix() {
    use LockStrength::{ForKeyShare, ForNoKeyUpdate, ForShare, ForUpdate};
    assert!(!lock_strengths_conflict(ForKeyShare, ForKeyShare));
    assert!(!lock_strengths_conflict(ForKeyShare, ForShare));
    assert!(!lock_strengths_conflict(ForKeyShare, ForNoKeyUpdate));
    assert!(lock_strengths_conflict(ForKeyShare, ForUpdate));
    assert!(!lock_strengths_conflict(ForShare, ForShare));
    assert!(lock_strengths_conflict(ForShare, ForNoKeyUpdate));
    assert!(lock_strengths_conflict(ForShare, ForUpdate));
    assert!(lock_strengths_conflict(ForNoKeyUpdate, ForNoKeyUpdate));
    assert!(lock_strengths_conflict(ForNoKeyUpdate, ForUpdate));
    assert!(lock_strengths_conflict(ForUpdate, ForUpdate));
}

#[test]
fn acquire_reports_40p01_on_a_wait_for_cycle() {
    let manager = RowLockManager::new();
    let left = manager.allocate_session();
    let right = manager.allocate_session();
    let table = manager.table_key("public.accounts");
    let row_one = RowLockKey { table, doc_id: 1 };
    let row_two = RowLockKey { table, doc_id: 2 };
    let cancel = uqa_core::CancellationToken::new();
    let grant = |session_id, key| {
        manager.acquire(&LockRequest {
            session_id,
            key,
            strength: LockStrength::ForUpdate,
            mark: 0,
            wait: uqa_sql::ast::LockWait::Block,
            cancel: &cancel,
            relation: "accounts",
        })
    };
    assert_granted(grant(left, row_one));
    assert_granted(grant(right, row_two));

    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            manager.acquire(&LockRequest {
                session_id: left,
                key: row_two,
                strength: LockStrength::ForUpdate,
                mark: 0,
                wait: uqa_sql::ast::LockWait::Block,
                cancel: &cancel,
                relation: "accounts",
            })
        });
        wait_until_registered(&manager, left);
        let error = grant(right, row_one).unwrap_err();
        assert_eq!(error.sqlstate(), Some("40P01"));
        manager.release_session(right);
        assert_granted(waiter.join().unwrap());
    });
    manager.release_session(left);
}

#[test]
fn savepoint_rollback_restores_the_pre_upgrade_strength() {
    let manager = RowLockManager::new();
    let holder = manager.allocate_session();
    let contender = manager.allocate_session();
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let cancel = uqa_core::CancellationToken::new();
    let acquire = |session_id, strength, mark, wait| {
        manager.acquire(&LockRequest {
            session_id,
            key,
            strength,
            mark,
            wait,
            cancel: &cancel,
            relation: "accounts",
        })
    };

    assert_granted(acquire(
        holder,
        LockStrength::ForKeyShare,
        0,
        uqa_sql::ast::LockWait::Block,
    ));
    assert_granted(acquire(
        holder,
        LockStrength::ForUpdate,
        1,
        uqa_sql::ast::LockWait::Block,
    ));
    manager.release_mark_above(holder, 0);
    assert_granted(acquire(
        contender,
        LockStrength::ForNoKeyUpdate,
        0,
        uqa_sql::ast::LockWait::NoWait,
    ));
}

#[test]
fn rolling_back_one_candidate_does_not_release_an_earlier_lock() {
    let manager = RowLockManager::new();
    let holder = manager.allocate_session();
    let contender = manager.allocate_session();
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let cancel = uqa_core::CancellationToken::new();
    let request = |session_id, strength, wait| LockRequest {
        session_id,
        key,
        strength,
        mark: 0,
        wait,
        cancel: &cancel,
        relation: "accounts",
    };
    let first = manager
        .acquire(&request(
            holder,
            LockStrength::ForShare,
            uqa_sql::ast::LockWait::Block,
        ))
        .unwrap();
    assert!(matches!(
        first,
        LockAcquire::Granted {
            acquisition: Some(_),
            ..
        }
    ));
    let repeated = manager
        .acquire(&request(
            holder,
            LockStrength::ForShare,
            uqa_sql::ast::LockWait::Block,
        ))
        .unwrap();
    assert!(matches!(
        repeated,
        LockAcquire::Granted {
            acquisition: None,
            ..
        }
    ));
    let error = manager
        .acquire(&request(
            contender,
            LockStrength::ForNoKeyUpdate,
            uqa_sql::ast::LockWait::NoWait,
        ))
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("55P03"));
}

#[test]
fn deadlock_edges_ignore_compatible_holders() {
    let waiter = 1;
    let compatible_holder = 2;
    let conflicting_holder = 3;
    let wanted = RowLockKey {
        table: 1,
        doc_id: 1,
    };
    let held_by_waiter = RowLockKey {
        table: 1,
        doc_id: 2,
    };
    let grant = |session_id, strength, acquisition_id| LockGrant {
        session_id,
        identity: None,
        acquisitions: vec![MarkedStrength {
            acquisition_id,
            strength,
            mark: 0,
            xid: None,
        }],
    };
    let mut state = LockTable {
        backends: HashMap::new(),
        rows: HashMap::from([
            (
                wanted,
                vec![
                    grant(compatible_holder, LockStrength::ForKeyShare, 1),
                    grant(conflicting_holder, LockStrength::ForShare, 2),
                ],
            ),
            (
                held_by_waiter,
                vec![grant(waiter, LockStrength::ForUpdate, 3)],
            ),
        ]),
        waiting: HashMap::from([(
            compatible_holder,
            HashMap::from([(held_by_waiter, LockStrength::ForUpdate)]),
        )]),
        relations: HashMap::new(),
        fast_path: super::fastpath::MemoryFastPath::default(),
        waiting_relations: RelationWaitQueues::default(),
        changes: Vec::new(),
        change_epoch: 0,
        active_change_observers: 0,
    };
    state
        .waiting
        .entry(waiter)
        .or_default()
        .insert(wanted, LockStrength::ForNoKeyUpdate);
    assert_eq!(state.resolve_wait(waiter), WaitResolution::Waiting);
}

#[test]
fn cancellation_removes_the_registered_wait_edge() {
    let manager = RowLockManager::new();
    let holder = manager.allocate_session();
    let waiter = manager.allocate_session();
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let holder_cancel = uqa_core::CancellationToken::new();
    assert_granted(manager.acquire(&LockRequest {
        session_id: holder,
        key,
        strength: LockStrength::ForUpdate,
        mark: 0,
        wait: uqa_sql::ast::LockWait::Block,
        cancel: &holder_cancel,
        relation: "accounts",
    }));
    let waiter_cancel = uqa_core::CancellationToken::new();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            manager.acquire(&LockRequest {
                session_id: waiter,
                key,
                strength: LockStrength::ForUpdate,
                mark: 0,
                wait: uqa_sql::ast::LockWait::Block,
                cancel: &waiter_cancel,
                relation: "accounts",
            })
        });
        wait_until_registered(&manager, waiter);
        waiter_cancel.cancel();
        let error = waiting.join().unwrap().unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
    });
    assert!(!manager.state.lock().waiting.contains_key(&waiter));
}

fn observed_modes(
    manager: &RowLockManager,
    target: &LockTarget,
) -> Vec<(i32, RelationLockMode, bool, bool)> {
    manager
        .observed_locks()
        .unwrap()
        .into_iter()
        .filter(|entry| &entry.target == target)
        .map(|entry| {
            (
                entry.pid,
                entry.mode,
                entry.fastpath,
                entry.wait_started.is_some(),
            )
        })
        .collect()
}

#[test]
fn cancelling_the_admitted_tuple_waiter_hands_the_version_to_its_successor() {
    let manager = Arc::new(RowLockManager::new());
    let holder = manager.allocate_backend_session(401).unwrap();
    let first = manager.allocate_backend_session(402).unwrap();
    let next = manager.allocate_backend_session(403).unwrap();
    let parent = manager.assign_transaction_id(holder).unwrap();
    let child = manager
        .assign_transaction_id_with_parent(holder, parent.assigned_xid())
        .unwrap();
    let xid = child.assigned_xid().unwrap();
    let key = RowLockKey {
        table: manager.table_key("accounts"),
        doc_id: 73,
    };
    let tag = TupleLockTag {
        relation: 18001,
        location: uqa_storage::TupleLocation::new(7, 3).unwrap(),
    };
    let baseline = manager.identities.retained_counts().0;
    let cancel_first = uqa_core::CancellationToken::new();
    let cancel = uqa_core::CancellationToken::new();
    let timeout = Duration::from_secs(15);
    cancel_first.set_lock_timeout(Some(timeout));
    cancel.set_lock_timeout(Some(timeout));
    let lock = |session_id, strength, cancel: &uqa_core::CancellationToken| {
        manager.acquire_transaction_row(
            &LockRequest {
                session_id,
                key,
                strength,
                mark: 0,
                wait: uqa_sql::ast::LockWait::Block,
                cancel,
                relation: "accounts",
            },
            (session_id == holder).then_some(xid),
            || {
                assert_ne!(session_id, holder, "uncontended rows need no tuple queue");
                Ok(Some(tag))
            },
            || Ok(None),
        )
    };
    let waiting_on = |pid, xid| {
        let target = LockTarget::Transaction(TransactionLockId::Assigned(xid));
        observed_modes(&manager, &target).contains(&(pid, RelationLockMode::Share, false, true))
    };
    let observed = || observed_modes(&manager, &LockTarget::Tuple(tag));
    assert_granted(lock(holder, LockStrength::ForUpdate, &cancel));
    std::thread::scope(|scope| {
        let admitted = scope.spawn(|| lock(first, LockStrength::ForShare, &cancel_first));
        wait_until_registered(&manager, first);
        let queued = scope.spawn(|| lock(next, LockStrength::ForUpdate, &cancel));
        let deadline = Instant::now() + timeout;
        while manager.blocking_pids(403).unwrap() != [402] && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let mut before_cancel = observed();
        assert!(waiting_on(402, xid));
        cancel_first.cancel();
        let error = admitted.join().unwrap().unwrap_err();
        wait_until_registered(&manager, next);
        let after_cancel = observed();
        assert!(waiting_on(403, xid));
        assert!(!waiting_on(402, xid));
        child.subcommit();
        let deadline = Instant::now() + timeout;
        while !waiting_on(403, parent.assigned_xid().unwrap()) {
            assert!(
                Instant::now() < deadline,
                "waiter did not follow the released subtransaction"
            );
            std::thread::yield_now();
        }
        let blockers = manager.blocking_pids(403).unwrap();
        manager.release_session(holder);
        assert_granted(queued.join().unwrap());
        assert_eq!(error.sqlstate(), Some("57014"));
        before_cancel.sort_by_key(|entry| entry.0);
        assert_eq!(
            before_cancel,
            [
                (402, RelationLockMode::RowShare, false, false),
                (403, RelationLockMode::AccessExclusive, false, true),
            ]
        );
        assert_eq!(
            after_cancel,
            [(403, RelationLockMode::AccessExclusive, false, false)]
        );
        assert_eq!(blockers, [401]);
    });
    manager.release_session(next);
    assert!(observed().is_empty());
    assert_eq!(manager.identities.retained_counts().0, baseline);
}

#[test]
fn repeated_cancelled_waits_leave_no_grants_or_wait_edges() {
    let manager = RowLockManager::new();
    let holder = manager.allocate_session();
    let waiter = manager.allocate_session();
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let holder_cancel = uqa_core::CancellationToken::new();
    assert_granted(manager.acquire(&LockRequest {
        session_id: holder,
        key,
        strength: LockStrength::ForUpdate,
        mark: 0,
        wait: uqa_sql::ast::LockWait::Block,
        cancel: &holder_cancel,
        relation: "accounts",
    }));

    for _ in 0..32 {
        let waiter_cancel = uqa_core::CancellationToken::new();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                manager.acquire(&LockRequest {
                    session_id: waiter,
                    key,
                    strength: LockStrength::ForUpdate,
                    mark: 0,
                    wait: uqa_sql::ast::LockWait::Block,
                    cancel: &waiter_cancel,
                    relation: "accounts",
                })
            });
            wait_until_registered(&manager, waiter);
            waiter_cancel.cancel();
            assert_eq!(
                waiting.join().unwrap().unwrap_err().sqlstate(),
                Some("57014")
            );
        });
        let state = manager.state.lock();
        assert!(!state.waiting.contains_key(&waiter));
        assert!(state.waiting_relations.for_session(waiter).is_none());
        assert!(manager.native_waits_empty());
        assert!(state
            .rows
            .get(&key)
            .is_some_and(|grants| grants.iter().all(|grant| grant.session_id == holder)));
    }

    manager.release_session(holder);
    assert_granted(manager.acquire(&LockRequest {
        session_id: waiter,
        key,
        strength: LockStrength::ForUpdate,
        mark: 0,
        wait: uqa_sql::ast::LockWait::NoWait,
        cancel: &holder_cancel,
        relation: "accounts",
    }));
    manager.release_session(waiter);
    let state = manager.state.lock();
    assert!(state.rows.is_empty());
    assert!(state.waiting.is_empty());
    assert!(state.waiting_relations.is_empty());
    assert!(manager.native_waits_empty());
}

#[test]
fn changed_row_versions_are_dropped_with_the_last_lock() {
    let manager = RowLockManager::new();
    let holder = manager.allocate_session();
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let cancel = uqa_core::CancellationToken::new();
    assert_granted(manager.acquire(&LockRequest {
        session_id: holder,
        key,
        strength: LockStrength::ForUpdate,
        mark: 0,
        wait: uqa_sql::ast::LockWait::Block,
        cancel: &cancel,
        relation: "accounts",
    }));
    manager
        .publish_row_changes(
            holder,
            [PendingRowChange {
                key,
                kind: PendingRowChangeKind::Update,
            }],
        )
        .unwrap();
    assert_eq!(manager.current_row_version("public.accounts", 1), 1);
    manager.release_session(holder);
    assert_eq!(manager.current_row_version("public.accounts", 1), 0);
    assert!(manager.state.lock().changes.is_empty());
}

#[test]
fn row_change_epochs_ignore_unrelated_commits() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let table = manager.table_key("public.accounts");
    let target = RowLockKey { table, doc_id: 1 };
    let unrelated = RowLockKey { table, doc_id: 2 };
    let changed_after = |doc_id, baseline: &RowChangeBaseline| {
        manager
            .conflicting_change_target_after(
                "public.accounts",
                doc_id,
                baseline,
                LockStrength::ForUpdate,
            )
            .unwrap()
            != RowChangeTarget::Unchanged
    };

    manager
        .publish_row_changes(
            writer,
            [PendingRowChange {
                key: unrelated,
                kind: PendingRowChangeKind::Update,
            }],
        )
        .unwrap();
    assert!(!changed_after(1, &baseline));
    assert!(changed_after(2, &baseline));

    let retry_baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    manager
        .publish_row_changes(
            writer,
            [PendingRowChange {
                key: target,
                kind: PendingRowChangeKind::Update,
            }],
        )
        .unwrap();
    assert!(changed_after(1, &retry_baseline));
    assert!(!changed_after(2, &retry_baseline));
}

#[test]
fn key_share_ignores_compatible_non_key_mutations() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    let cancel = uqa_core::CancellationToken::new();
    assert_granted(manager.acquire(&LockRequest {
        session_id: writer,
        key,
        strength: LockStrength::ForNoKeyUpdate,
        mark: 0,
        wait: uqa_sql::ast::LockWait::Block,
        cancel: &cancel,
        relation: "accounts",
    }));
    manager
        .publish_row_changes(
            writer,
            [PendingRowChange {
                key,
                kind: PendingRowChangeKind::Update,
            }],
        )
        .unwrap();
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                1,
                &baseline,
                LockStrength::ForKeyShare
            )
            .unwrap(),
        RowChangeTarget::Unchanged
    );
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                1,
                &baseline,
                LockStrength::ForShare
            )
            .unwrap(),
        RowChangeTarget::Present(1)
    );
}

#[test]
fn conflicting_change_targets_follow_primary_key_rewrites() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let table = manager.table_key("public.accounts");
    let old = RowLockKey { table, doc_id: 1 };
    let new = RowLockKey { table, doc_id: 2 };

    manager
        .publish_row_changes(
            writer,
            [
                PendingRowChange {
                    key: old,
                    kind: PendingRowChangeKind::Delete,
                },
                PendingRowChange {
                    key: new,
                    kind: PendingRowChangeKind::Insert,
                },
                PendingRowChange {
                    key: old,
                    kind: PendingRowChangeKind::Rewrite(new),
                },
            ],
        )
        .unwrap();
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                1,
                &baseline,
                LockStrength::ForUpdate,
            )
            .unwrap(),
        RowChangeTarget::Present(2)
    );
}

#[test]
fn physical_change_targets_follow_rewrites_across_relations() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let source = RowLockKey {
        table: manager.table_key("public.items_low"),
        doc_id: 1,
    };
    let destination = RowLockKey {
        table: manager.table_key("public.items_high"),
        doc_id: 9,
    };
    manager
        .publish_row_changes(
            writer,
            [
                PendingRowChange {
                    key: source,
                    kind: PendingRowChangeKind::Delete,
                },
                PendingRowChange {
                    key: destination,
                    kind: PendingRowChangeKind::Insert,
                },
                PendingRowChange {
                    key: source,
                    kind: PendingRowChangeKind::Rewrite(destination),
                },
            ],
        )
        .unwrap();
    assert_eq!(
        manager
            .physical_row_successor_after("public.items_low", 1, &baseline)
            .unwrap(),
        PhysicalRowChangeTarget::Present {
            table_hash: RowLockManager::stable_table_hash("public.items_high"),
            doc_id: 9,
        }
    );
    assert_eq!(
        manager
            .row_successor_after("public.items_low", 1, &baseline)
            .unwrap(),
        RowChangeTarget::Deleted
    );
}

#[test]
fn delete_then_reinsert_of_the_same_key_terminates_the_old_generation() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let key = RowLockKey {
        table: manager.table_key("public.accounts"),
        doc_id: 1,
    };
    manager
        .publish_row_changes(
            writer,
            [
                PendingRowChange {
                    key,
                    kind: PendingRowChangeKind::Delete,
                },
                PendingRowChange {
                    key,
                    kind: PendingRowChangeKind::Insert,
                },
            ],
        )
        .unwrap();
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                1,
                &baseline,
                LockStrength::ForUpdate,
            )
            .unwrap(),
        RowChangeTarget::Deleted
    );
}

#[test]
fn primary_key_rewrite_chains_keep_commit_order() {
    let manager = Arc::new(RowLockManager::new());
    let writer = manager.allocate_session();
    let _observation = manager.begin_change_observation();
    let baseline = RowChangeBaseline {
        epoch: manager.current_change_epoch(),
        cross_sequence: 0,
        _retention: None,
        _manager: None,
    };
    let table = manager.table_key("public.accounts");
    let three = RowLockKey { table, doc_id: 3 };
    let two = RowLockKey { table, doc_id: 2 };
    let one = RowLockKey { table, doc_id: 1 };
    manager
        .publish_row_changes(
            writer,
            [
                PendingRowChange {
                    key: three,
                    kind: PendingRowChangeKind::Delete,
                },
                PendingRowChange {
                    key: two,
                    kind: PendingRowChangeKind::Insert,
                },
                PendingRowChange {
                    key: three,
                    kind: PendingRowChangeKind::Rewrite(two),
                },
                PendingRowChange {
                    key: two,
                    kind: PendingRowChangeKind::Delete,
                },
                PendingRowChange {
                    key: one,
                    kind: PendingRowChangeKind::Insert,
                },
                PendingRowChange {
                    key: two,
                    kind: PendingRowChangeKind::Rewrite(one),
                },
            ],
        )
        .unwrap();
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                3,
                &baseline,
                LockStrength::ForUpdate,
            )
            .unwrap(),
        RowChangeTarget::Present(1)
    );
}

#[test]
fn a_new_row_rewritten_in_its_inserting_transaction_has_no_old_generation() {
    let table = 1;
    let old = RowLockKey { table, doc_id: 3 };
    let new = RowLockKey { table, doc_id: 2 };
    let normalized = normalize_pending_row_changes([
        PendingRowChange {
            key: old,
            kind: PendingRowChangeKind::Insert,
        },
        PendingRowChange {
            key: old,
            kind: PendingRowChangeKind::Delete,
        },
        PendingRowChange {
            key: new,
            kind: PendingRowChangeKind::Insert,
        },
        PendingRowChange {
            key: old,
            kind: PendingRowChangeKind::Rewrite(new),
        },
    ]);
    assert!(normalized.is_empty(), "unexpected changes: {normalized:?}");
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[test]
fn durable_change_journal_retains_history_beyond_the_old_ring_capacity() {
    let directory = tempfile::tempdir().unwrap();
    let manager = RowLockManager::for_database_file(&directory.path().join("journal.db"));
    let writer = manager.allocate_session();
    let cancel = uqa_core::CancellationToken::new();
    let baseline = manager
        .begin_change_snapshot(&cancel)
        .unwrap()
        .baseline()
        .unwrap();
    let table = manager.table_key("public.accounts");
    let mut changes = (10_000..15_000)
        .map(|doc_id| PendingRowChange {
            key: RowLockKey { table, doc_id },
            kind: PendingRowChangeKind::Update,
        })
        .collect::<Vec<_>>();
    changes.push(PendingRowChange {
        key: RowLockKey { table, doc_id: 1 },
        kind: PendingRowChangeKind::Update,
    });
    manager.publish_row_changes(writer, changes).unwrap();
    assert_eq!(
        manager
            .conflicting_change_target_after(
                "public.accounts",
                1,
                &baseline,
                LockStrength::ForUpdate,
            )
            .unwrap(),
        RowChangeTarget::Present(1)
    );
}

#[test]
fn change_gate_wait_observes_statement_cancellation() {
    let manager = Arc::new(RowLockManager::new());
    let holder_cancel = uqa_core::CancellationToken::new();
    let _publication = manager.begin_change_publication(&holder_cancel).unwrap();
    let waiter_manager = Arc::clone(&manager);
    let waiter_cancel = uqa_core::CancellationToken::new();
    let cancel = waiter_cancel.clone();
    let waiter = std::thread::spawn(move || {
        waiter_manager
            .begin_change_snapshot(&waiter_cancel)
            .map(|_| ())
    });

    std::thread::sleep(Duration::from_millis(100));
    cancel.cancel();
    let error = waiter.join().unwrap().unwrap_err();

    assert_eq!(error.sqlstate(), Some("57014"));
}

#[test]
fn change_gate_timeout_is_reported_as_lock_not_available() {
    assert_eq!(change_gate_timeout().sqlstate(), Some("55P03"));
}

#[test]
fn writer_preparation_allows_snapshot_admission_but_serializes_other_writers() {
    let manager = RowLockManager::new();
    let cancel = uqa_core::CancellationToken::new();
    let prepared = manager.begin_change_preparation(&cancel).unwrap();
    assert!(manager.change_preparation.try_write().is_none());
    let snapshot = manager.begin_change_snapshot(&cancel).unwrap();
    snapshot.baseline().unwrap();
    drop(snapshot);
    let published = manager.begin_change_publication(&cancel).unwrap();
    assert!(manager.change_gate.try_read().is_none());
    drop(published);
    drop(prepared);
    assert!(manager.change_preparation.try_write().is_some());
    manager.begin_change_snapshot(&cancel).unwrap();
}

impl RowLockManager {
    pub(super) fn native_waits_empty(&self) -> bool {
        self.coordinator()
            .unwrap()
            .is_none_or(|coordinator| !coordinator.has_local_waits())
    }
}

#[test]
fn transaction_age_samples_once_without_claiming_an_id() {
    let manager = Arc::new(RowLockManager::new());
    let owner = manager.allocate_backend_session(401).unwrap();
    let sibling = manager.allocate_backend_session(402).unwrap();
    let frame = manager.begin_virtual_transaction(owner).unwrap();
    let read = || manager.stable_latest_xid(owner).unwrap();
    let next = read();
    let peer = manager.assign_transaction_id(sibling).unwrap();
    assert_eq!(peer.assigned_xid(), Some(next));
    assert_eq!(read(), next);
    let own = manager.assign_transaction_id(owner).unwrap();
    assert_ne!(own.assigned_xid(), Some(next));
    assert_eq!(read(), next);
    drop((peer, own, frame));

    let _frame = manager.begin_virtual_transaction(owner).unwrap();
    let top = manager.assign_transaction_id(owner).unwrap();
    let _sub = manager
        .assign_transaction_id_with_parent(owner, top.assigned_xid())
        .unwrap();
    assert_eq!(Some(read()), top.assigned_xid());
}
