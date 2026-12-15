//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A second process claiming rows of the same database.

use std::io::{BufRead, Write};
use std::process::{Child, Stdio};

use crate::row_locks::lock_strengths_conflict;

use super::*;

const RESPONSE_PREFIX: &str = "UQA_ROW_CLAIM_RESPONSE ";

struct Peer {
    child: Child,
    responses: std::sync::mpsc::Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
}

pub(in crate::row_locks::cross_process::file) fn rejects_peer(
    path: &std::path::Path,
    expected: &str,
) {
    let mut peer = Peer::spawn(path, true);
    let error = peer.response();
    assert!(error.contains(expected), "{error}");
    assert!(peer.child.wait().unwrap().success());
}

impl Peer {
    fn start(path: &std::path::Path) -> Self {
        Self::start_with_mapping(path, true)
    }

    fn start_with_mapping(path: &std::path::Path, mapping: bool) -> Self {
        let mut peer = Self::spawn(path, mapping);
        assert_eq!(peer.response(), "ready");
        peer
    }

    fn spawn(path: &std::path::Path, mapping: bool) -> Self {
        let mut child = lock_peer_command!(row_claim_peer)
            .env("UQA_ROW_CLAIM_TEST_PATH", path)
            .env(
                "UQA_ROW_CLAIM_TEST_MAPPING",
                if mapping { "1" } else { "0" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, responses) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some((_, response)) = line.split_once(RESPONSE_PREFIX) {
                    if send.send(response.to_owned()).is_err() {
                        break;
                    }
                }
            }
        });
        Self {
            child,
            responses,
            reader: Some(reader),
        }
    }

    fn request(&mut self, request: &str) -> String {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
        self.response()
    }

    fn response(&mut self) -> String {
        self.responses
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|error| {
                panic!(
                    "row claim peer response failed: {error}; status {:?}",
                    self.child.try_wait()
                )
            })
    }

    fn terminate(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn respond(value: impl std::fmt::Display) {
    println!("{RESPONSE_PREFIX}{value}");
    std::io::stdout().flush().unwrap();
}

/// `claim` and `release` take a strength index, a first row, a row count and a session.
#[test]
#[ignore = "subprocess entry point for the row claim tests"]
fn row_claim_peer() {
    let path = std::env::var_os("UQA_ROW_CLAIM_TEST_PATH").unwrap();
    let coordinator = match FileLockCoordinator::open(std::path::Path::new(&path)) {
        Ok(coordinator) => coordinator,
        Err(error) => {
            respond(error);
            return;
        }
    };
    if std::env::var("UQA_ROW_CLAIM_TEST_MAPPING").as_deref() == Ok("0") {
        coordinator.claim_mapping.lock().disable();
    }
    respond("ready");
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let mut command = line.split_whitespace();
        let operation = command.next().unwrap();
        match operation {
            "share-relation" => {
                let oid = command.next().unwrap().parse().unwrap();
                let bytes = crate::row_locks::LockRelationIdentity::SharedObject {
                    class_id: uqa_sql::catalog::dependencies::RELATION_CLASS,
                    oid,
                }
                .stable_bytes();
                coordinator
                    .try_relation_claim(
                        PEER_SESSION,
                        &bytes,
                        crate::row_locks::RelationLockMode::Share,
                    )
                    .unwrap()
                    .unwrap();
                respond("granted");
            }
            "own-xid" => {
                let xid = command.next().unwrap().parse().unwrap();
                let claim = crate::row_locks::transaction_locks::native_claim(
                    crate::row_locks::TransactionLockId::Assigned(xid),
                );
                coordinator
                    .try_claim(PEER_SESSION, &[claim])
                    .unwrap()
                    .unwrap();
                respond("granted");
            }
            "backend" => {
                let pid = command.next().unwrap().parse().unwrap();
                coordinator.register_backend(PEER_SESSION, pid).unwrap();
                respond("registered");
            }
            "blockers" => {
                let pid = command.next().unwrap().parse().unwrap();
                respond(format!(
                    "{:?}",
                    coordinator.blocking_backend_pids(pid).unwrap()
                ));
            }
            "claim" | "release" => {
                let mut number = || command.next().map(|word| word.parse::<u64>().unwrap());
                let strength = STRENGTHS[number().unwrap() as usize];
                let first = number().unwrap();
                let count = number().unwrap_or(1);
                let session = number().unwrap_or(PEER_SESSION);
                if operation == "release" {
                    let all = (first..first + count)
                        .flat_map(|doc_id| claims(doc_id, strength))
                        .collect::<Vec<_>>();
                    coordinator.release(session, &all);
                    respond("released");
                } else {
                    let blocked = (first..first + count).find_map(|doc_id| {
                        coordinator
                            .try_claim(session, &claims(doc_id, strength))
                            .unwrap()
                            .err()
                    });
                    match blocked {
                        Some(claim) => {
                            respond(format!("conflict {} {}", claim.offset, claim.write));
                        }
                        None => respond("granted"),
                    }
                }
            }
            _ => panic!("unexpected row claim peer command {line}"),
        }
    }
}

fn index(strength: LockStrength) -> usize {
    STRENGTHS
        .iter()
        .position(|candidate| *candidate == strength)
        .unwrap()
}

#[test]
fn foreign_strong_relation_transfers_its_tag_and_releases_its_partition_on_exit() {
    use crate::row_locks::{LockTarget, RelationLockMode, RowLockManager};
    use RelationLockMode::{AccessShare, RowExclusive, RowShare};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("relation-partition.db");
    let manager = RowLockManager::for_database_file(&path);
    let owner = manager.allocate_backend_session(751).unwrap();
    let acquire = |oid, mode| {
        manager
            .acquire_relation(
                owner,
                manager.relation_oid_key(oid),
                mode,
                0,
                &uqa_core::CancellationToken::new(),
            )
            .unwrap();
    };
    let fast = |oid, mode| {
        manager
            .observed_locks()
            .unwrap()
            .into_iter()
            .find(|lock| {
                lock.pid == 751 && lock.target == LockTarget::RelationOid(oid) && lock.mode == mode
            })
            .expect("granted relation mode")
            .fastpath
    };
    let mut peer = Peer::start(&path);
    assert_eq!(peer.request("backend 752"), "registered");
    acquire(16_423, AccessShare);
    acquire(16_558, AccessShare);
    assert!(fast(16_423, AccessShare));
    assert_eq!(peer.request("share-relation 16423"), "granted");
    assert!(!fast(16_423, AccessShare));
    assert!(fast(16_558, AccessShare));
    acquire(16_558, RowShare);
    assert!(!fast(16_558, RowShare));
    peer.terminate();
    acquire(16_558, RowExclusive);
    assert!(fast(16_558, RowExclusive));
    manager.release_session(owner);
}

#[test]
fn cross_process_row_blockers_use_database_backend_pids_until_the_holder_exits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backend-locks.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    // Per-process session numbers can match even though the SQL sessions and their PIDs are distinct.
    coordinator.register_backend(PEER_SESSION, 751).unwrap();
    let mut peer = Peer::start(&path);
    assert_eq!(peer.request("backend 752"), "registered");
    assert_eq!(peer.request("claim 3 7"), "granted");
    let requested = claims(7, LockStrength::ForUpdate);
    let blocked = coordinator
        .try_claim(PEER_SESSION, &requested)
        .unwrap()
        .unwrap_err();
    coordinator.register_wait(PEER_SESSION, blocked).unwrap();
    assert_eq!(coordinator.blocking_backend_pids(751).unwrap(), [752]);
    assert_eq!(peer.request("blockers 751"), "[752]");
    assert!(coordinator.blocking_backend_pids(752).unwrap().is_empty());
    peer.terminate();
    assert!(coordinator.blocking_backend_pids(751).unwrap().is_empty());
    assert!(coordinator.blocking_backend_pids(752).unwrap().is_empty());
    coordinator.clear_wait(PEER_SESSION).unwrap();
    assert_eq!(coordinator.try_claim(PEER_SESSION, &requested), Ok(Ok(())));
    coordinator.release(PEER_SESSION, &requested);
    coordinator.unregister_backend(PEER_SESSION).unwrap();
}

#[test]
fn a_foreign_transaction_lock_ends_when_its_backend_process_exits() {
    use crate::row_locks::TransactionLockId;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("transaction-observation.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    coordinator.register_backend(PEER_SESSION, 801).unwrap();
    let mut peer = Peer::start(&path);
    assert_eq!(peer.request("backend 802"), "registered");
    assert_eq!(peer.request("own-xid 777"), "granted");
    assert_eq!(peer.request("blockers 802"), "[]");
    assert_eq!(
        coordinator.transaction_locks().unwrap(),
        [(802, TransactionLockId::Assigned(777))]
    );
    peer.terminate();
    assert!(coordinator.transaction_locks().unwrap().is_empty());
}

#[test]
fn conflicting_foreign_batch_restores_attempt_before_ordered_waits() {
    use crate::row_locks::{LockAcquire, LockRequest, RowLockKey, RowLockManager};
    use uqa_sql::ast::LockWait;

    for skip in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("batch.db");
        let manager = RowLockManager::for_database_file(&path);
        let mut peer = Peer::start(&path);
        assert_eq!(peer.request("claim 3 2"), "granted");
        let cancel = uqa_core::CancellationToken::new();
        let table = manager.table_key(std::str::from_utf8(RELATION).unwrap());
        let requests = (1..=3)
            .map(|doc_id| LockRequest {
                session_id: PARENT_SESSION,
                key: RowLockKey { table, doc_id },
                strength: LockStrength::ForUpdate,
                mark: 0,
                wait: if skip {
                    LockWait::SkipLocked
                } else {
                    LockWait::NoWait
                },
                cancel: &cancel,
                relation: "row_claim_test",
            })
            .collect::<Vec<_>>();
        let result = manager.acquire_batch(&requests);
        if skip {
            let result = result.unwrap();
            assert!(matches!(result[0], LockAcquire::Granted { .. }));
            assert_eq!(result[1], LockAcquire::Skipped);
            assert!(matches!(result[2], LockAcquire::Granted { .. }));
            assert!(peer.request("claim 3 3").starts_with("conflict "));
        } else {
            assert_eq!(result.unwrap_err().sqlstate(), Some("55P03"));
            assert_eq!(peer.request("claim 3 3"), "granted");
        }
        assert!(peer.request("claim 3 1").starts_with("conflict "));
        manager.release_session(PARENT_SESSION);
        assert_eq!(peer.request("claim 3 1"), "granted");
    }
}

#[test]
fn mapped_and_positioned_processes_share_claim_publication_and_release() {
    for parent_mapped in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mixed.db");
        let coordinator = FileLockCoordinator::open(&path).unwrap();
        if !parent_mapped {
            coordinator.claim_mapping.lock().disable();
        }
        let mut peer = Peer::start_with_mapping(&path, !parent_mapped);
        claim(&coordinator, PARENT_SESSION, 1, LockStrength::ForUpdate);
        assert_eq!(peer.request("claim 3 2"), "granted");
        assert!(peer.request("claim 3 1").starts_with("conflict "));
        assert!(coordinator
            .try_claim(PARENT_SESSION, &claims(2, LockStrength::ForUpdate))
            .unwrap()
            .is_err());
        coordinator.release(PARENT_SESSION, &claims(1, LockStrength::ForUpdate));
        assert_eq!(peer.request("claim 3 1"), "granted");
        assert_eq!(peer.request("release 3 2"), "released");
        claim(&coordinator, PARENT_SESSION, 2, LockStrength::ForUpdate);
        peer.terminate();
        claim(&coordinator, PARENT_SESSION, 1, LockStrength::ForUpdate);
    }
}

#[test]
fn the_tuple_lock_matrix_holds_between_processes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("matrix.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    let mut peer = Peer::start(&path);
    for held in STRENGTHS {
        assert_eq!(peer.request(&format!("claim {} 1", index(held))), "granted");
        for wanted in STRENGTHS {
            let result = coordinator
                .try_claim(PARENT_SESSION, &claims(1, wanted))
                .unwrap();
            assert_eq!(
                result.is_err(),
                lock_strengths_conflict(held, wanted),
                "{held:?} {wanted:?}"
            );
            if let Err(blocked) = result {
                // The reported claim is one the request made, and the peer's session holds it.
                assert!(claims(1, wanted).contains(&blocked), "{held:?} {wanted:?}");
                let holders = coordinator.holder_sessions(blocked, 0).unwrap();
                assert_eq!(holders.len(), 1);
                assert_eq!(holders[0].session, PEER_SESSION);
                assert_eq!(holders[0].pid, peer.child.id());
                assert_eq!(holders[0].offset, blocked.offset);
            } else {
                coordinator.release(PARENT_SESSION, &claims(1, wanted));
            }
            // A row the peer does not hold is never blocked.
            claim(&coordinator, PARENT_SESSION, 2, wanted);
            coordinator.release(PARENT_SESSION, &claims(2, wanted));
        }
        assert_eq!(
            peer.request(&format!("release {} 1", index(held))),
            "released"
        );
    }
    assert_eq!(stored(&coordinator).1.len(), 0);
}

#[test]
fn a_blocked_claim_leaves_nothing_behind_and_succeeds_after_the_release() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    let mut peer = Peer::start(&path);
    claim(&coordinator, PARENT_SESSION, 1, LockStrength::ForShare);
    assert_eq!(peer.request("claim 1 1"), "granted");
    let update = claims(1, LockStrength::ForUpdate);
    // The parent's own shared claim does not hide the peer's: the upgrade is blocked on the row byte.
    assert_eq!(
        coordinator.try_claim(PARENT_SESSION, &update),
        Ok(Err(update[1]))
    );
    assert_eq!(
        modes(&coordinator),
        [
            (PARENT_SESSION, Mode::None, Mode::Shared),
            (PEER_SESSION, Mode::None, Mode::Shared)
        ]
    );
    assert_eq!(
        coordinator
            .state
            .lock()
            .rows
            .counts(PARENT_SESSION, row_claim_address(update[0]).unwrap().0),
        Counts {
            row_shared: 1,
            ..Counts::default()
        }
    );
    assert_eq!(
        peer.request("claim 3 1"),
        format!("conflict {} true", update[1].offset)
    );
    assert_eq!(peer.request("release 1 1"), "released");
    assert_eq!(coordinator.try_claim(PARENT_SESSION, &update), Ok(Ok(())));
    assert_eq!(
        modes(&coordinator),
        [(PARENT_SESSION, Mode::Exclusive, Mode::Exclusive)]
    );
}

#[test]
fn the_claims_of_a_killed_process_are_discarded() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("killed.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    let mut peer = Peer::start(&path);
    assert_eq!(peer.request("claim 3 1 500"), "granted");
    let update = claims(250, LockStrength::ForUpdate);
    assert!(coordinator
        .try_claim(PARENT_SESSION, &update)
        .unwrap()
        .is_err());
    peer.terminate();
    assert!(coordinator
        .holder_sessions(update[0], 0)
        .unwrap()
        .is_empty());
    assert_eq!(coordinator.try_claim(PARENT_SESSION, &update), Ok(Ok(())));
    // Only the dead claim that blocked was removed; the others block nothing and stay until the table is rebuilt.
    let entries = stored(&coordinator).1;
    assert_eq!(entries.len(), 500);
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.session == PARENT_SESSION)
            .count(),
        1
    );
    for doc_id in 1000..3200 {
        claim(
            &coordinator,
            PARENT_SESSION,
            doc_id,
            LockStrength::ForUpdate,
        );
    }
    let (header, entries) = stored(&coordinator);
    assert!(header.capacity_log2 > table::INITIAL_CAPACITY_LOG2);
    assert_eq!(entries.len(), 2201);
    assert!(entries.iter().all(|entry| entry.session == PARENT_SESSION));
}

#[test]
fn growing_the_table_keeps_the_claims_of_every_process() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("growth.db");
    let coordinator = FileLockCoordinator::open(&path).unwrap();
    let mut peer = Peer::start(&path);
    assert_eq!(peer.request("claim 3 1 10"), "granted");
    for doc_id in 100..6100 {
        claim(
            &coordinator,
            PARENT_SESSION,
            doc_id,
            LockStrength::ForUpdate,
        );
    }
    let (header, entries) = stored(&coordinator);
    assert!(header.capacity_log2 > table::INITIAL_CAPACITY_LOG2);
    assert_eq!(entries.len(), 6010);
    for doc_id in 1..=10 {
        assert!(coordinator
            .try_claim(PARENT_SESSION, &claims(doc_id, LockStrength::ForKeyShare))
            .unwrap()
            .is_err());
    }
    // The peer reads the rebuilt table and still finds the parent's claims.
    assert!(peer.request("claim 0 100 6000").starts_with("conflict "));
    assert_eq!(peer.request("claim 0 6100 3000"), "granted");

    // Another process is attached, so releasing everything does not reset the table.
    let all = (100..6100)
        .flat_map(|doc_id| claims(doc_id, LockStrength::ForUpdate))
        .collect::<Vec<_>>();
    coordinator.release(PARENT_SESSION, &all);
    let (released, entries) = stored(&coordinator);
    assert_eq!(
        released.capacity_log2,
        header.capacity_log2.max(released.capacity_log2)
    );
    assert_eq!(entries.len(), 3010);
    assert_eq!(peer.request("release 0 6100 3000"), "released");
    assert_eq!(peer.request("release 3 1 10"), "released");
    assert_eq!(stored(&coordinator).1.len(), 0);
}
