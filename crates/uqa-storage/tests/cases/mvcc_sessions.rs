//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session algorithms use a fault-injectable in-memory record owner, without provider dependencies.

#[path = "mvcc_sessions/batches.rs"]
mod batches;
#[path = "mvcc_sessions/cancellation.rs"]
mod cancellation;
#[path = "mvcc_sessions/commands.rs"]
mod commands;
#[path = "mvcc_sessions/compound.rs"]
mod compound;
#[path = "mvcc_sessions/contracts.rs"]
mod contracts;
#[path = "mvcc_sessions/deletions.rs"]
mod deletions;
#[path = "mvcc_sessions/diskann.rs"]
mod diskann;
#[path = "mvcc_sessions/documents.rs"]
mod documents;
#[path = "mvcc_sessions/graph.rs"]
mod graph;
#[path = "mvcc_sessions/guards.rs"]
mod guards;
#[path = "mvcc_sessions/hnsw_merging.rs"]
mod hnsw_merging;
#[path = "mvcc_sessions/identifiers.rs"]
mod identifiers;
#[path = "mvcc_sessions/maintenance.rs"]
mod maintenance;
#[path = "mvcc_sessions/metadata.rs"]
mod metadata;
#[path = "mvcc_sessions/model_counters.rs"]
mod model_counters;
#[path = "mvcc_sessions/monitor.rs"]
mod monitor;
#[path = "mvcc_sessions/notifications.rs"]
mod notifications;
#[path = "mvcc_sessions/occurrence_merging.rs"]
mod occurrence_merging;
#[path = "mvcc_sessions/occurrence_rebuild.rs"]
mod occurrence_rebuild;
#[path = "mvcc_sessions/occurrences.rs"]
mod occurrences;
#[path = "mvcc_sessions/read_limits.rs"]
mod read_limits;
#[path = "mvcc_sessions/retained.rs"]
mod retained;
#[path = "mvcc_sessions/retained_sources.rs"]
mod retained_sources;
#[path = "mvcc_sessions/sequence_durability.rs"]
mod sequence_durability;
#[path = "mvcc_sessions/sequences.rs"]
mod sequences;
#[path = "mvcc_sessions/serializable.rs"]
mod serializable;
#[path = "mvcc_sessions/vector_merging.rs"]
mod vector_merging;

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use uqa_core::memory::MemoryBudget;
use uqa_storage::mvcc::*;
use uqa_storage::read_control::StorageReadControl;
use uqa_storage::{KeyValueStore, StorageBackendError};

#[test]
fn complete_read_view_identity_distinguishes_private_branches_and_pinned_commits() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = persistence.session(1 << 20);
    let baseline = a.read_view_revision().unwrap().unwrap();
    assert!(Some(baseline.clone()) == b.read_view_revision().unwrap());
    a.begin_transaction().unwrap();
    a.savepoint("empty").unwrap();
    assert!(Some(baseline.clone()) == a.read_view_revision().unwrap());
    a.put(b"a", b"first").unwrap();
    let first = a.read_view_revision().unwrap().unwrap();
    assert!(first != baseline);
    assert!(Some(baseline.clone()) == b.read_view_revision().unwrap());
    a.savepoint("first").unwrap();
    a.put(b"a", b"second").unwrap();
    let discarded = a.read_view_revision().unwrap().unwrap();
    assert!(discarded != first);
    a.rollback_to_savepoint("first").unwrap();
    assert!(Some(first.clone()) == a.read_view_revision().unwrap());
    a.put(b"a", b"second").unwrap();
    assert!(Some(discarded) != a.read_view_revision().unwrap());
    a.rollback_to_savepoint("empty").unwrap();
    assert!(Some(baseline.clone()) == a.read_view_revision().unwrap());
    b.put(b"b", b"committed").unwrap();
    assert!(Some(baseline.clone()) == a.read_view_revision().unwrap());
    a.refresh_transaction_snapshot(&uqa_core::CancellationToken::new())
        .unwrap();
    assert!(Some(baseline) != a.read_view_revision().unwrap());
    assert!(a.read_view_revision().unwrap() == b.read_view_revision().unwrap());
    a.rollback_transaction().unwrap();
}

#[test]
fn paired_handles_require_the_same_reported_transaction_context() {
    use uqa_storage::{
        KeyValueCatalog, KeyValueStorageBackend, MemoryKeyValueStore, PersistentStorageSession,
        StorageSessionMismatch,
    };

    let persistence = Persistence::new();
    let a: Arc<dyn KeyValueStore> = Arc::new(persistence.session(1 << 20));
    let b = a.open_session().unwrap();
    let legacy: Arc<dyn KeyValueStore> = Arc::new(MemoryKeyValueStore::new());
    for (catalog, backend, expected) in [
        (a.clone(), a.clone(), true),
        (a.clone(), b, false),
        (a.clone(), legacy.clone(), false),
        (legacy.clone(), a.clone(), false),
        (legacy.clone(), legacy, true),
    ] {
        let pair = PersistentStorageSession::new(
            Arc::new(KeyValueCatalog::new(catalog)),
            Arc::new(KeyValueStorageBackend::new(backend)),
        );
        match pair.validate_transaction_affinity() {
            Ok(()) => assert!(expected),
            Err(StorageBackendError::Backend { source, .. }) => {
                assert!(!expected);
                assert!(source.downcast_ref::<StorageSessionMismatch>().is_some());
            }
            Err(error) => panic!("unexpected affinity error: {error}"),
        }
    }
    assert!(!a.in_transaction());
    assert_eq!(a.scan_prefix(b"").unwrap().len(), 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitFault {
    None,
    LoseReply,
    Reject,
    CorruptReply,
    LoseBeforeCommit,
    ConcurrentCommit,
    ReclaimDiskANNMapping,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AbortFault {
    None,
    Reject,
    LoseReply,
}

struct State {
    next: u64,
    identifiers: BTreeMap<Vec<u8>, u64>,
    /// Each physical allocation's namespace and observed value; reservations record no value.
    identifier_requests: Vec<(Vec<u8>, Option<u64>)>,
    identifier_fault: bool,
    receipts: BTreeMap<u64, CommitStatus>,
    commit_fault: CommitFault,
    abort_fault: AbortFault,
    attempts: Vec<CommitFingerprint>,
    required_keys: Vec<Vec<u8>>,
    acknowledgements: Vec<ReceiptAcknowledgement>,
    acknowledgement_fault: bool,
    sequence_syncs: usize,
    sequence_sync_fault: bool,
    sequence_publications: Vec<SequencePublicationLease>,
    /// The commit monitor's value, for a test that gives the persistence one.
    monitor: Option<u64>,
    captures: usize,
    occurrence_resolutions: usize,
    /// Counts the monitor values its snapshots adopt, for a test whose snapshots can.
    adoptions: Option<Arc<std::sync::atomic::AtomicUsize>>,
}
struct Persistence {
    store: MemoryVersionStore,
    state: Mutex<State>,
    serializable: Mutex<serializable::Fixture>,
    resources: Arc<LocalSerializableState>,
}

impl Persistence {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            store: MemoryVersionStore::new(&MemoryBudget::new(1 << 24)),
            serializable: Mutex::new(serializable::Fixture::new()),
            resources: Arc::new(LocalSerializableState::default()),
            state: Mutex::new(State {
                next: 0,
                identifiers: BTreeMap::new(),
                identifier_requests: Vec::new(),
                identifier_fault: false,
                receipts: BTreeMap::new(),
                commit_fault: CommitFault::None,
                abort_fault: AbortFault::None,
                attempts: Vec::new(),
                required_keys: Vec::new(),
                acknowledgements: Vec::new(),
                acknowledgement_fault: false,
                sequence_syncs: 0,
                sequence_sync_fault: false,
                sequence_publications: Vec::new(),
                monitor: None,
                captures: 0,
                occurrence_resolutions: 0,
                adoptions: None,
            }),
        })
    }
    fn session(self: &Arc<Self>, retained_bytes: usize) -> VersionedKeyValueStore {
        VersionedKeyValueStore::new(
            self.clone(),
            None,
            VersionedSessionOptions { retained_bytes },
        )
    }
}

impl ResourceLeaseProvider for Persistence {
    fn try_acquire_resource(
        &self,
        id: ResourceLeaseId,
        request: ResourceLeaseRequest,
        control: &StorageReadControl,
    ) -> VersionResult<Option<ResourceLease>> {
        if id.database() != self.database_id() {
            return Err(VersionError::WrongDatabase);
        }
        self.resources
            .with_admission(&Arc::new(self.store.clone()), control, |leases| {
                retain_local_resource(leases, id, request, control)
            })
    }
}

impl VersionedPersistence for Persistence {
    fn occurrence_record_layout(&self) -> &dyn OccurrenceRecordLayout {
        self.state.lock().occurrence_resolutions += 1;
        &uqa_storage::key_value::KeyValueOccurrenceRecords
    }

    fn sequence_value_persistence(
        &self,
        owner: SequencePublicationLease,
    ) -> Option<Arc<dyn VersionedPersistence>> {
        self.state.lock().sequence_publications.push(owner);
        None
    }

    fn synchronize_sequence_values(&self, control: &StorageReadControl) -> VersionResult<()> {
        control.check()?;
        let mut state = self.state.lock();
        state.sequence_syncs += 1;
        if std::mem::take(&mut state.sequence_sync_fault) {
            return Err(StorageBackendError::Other(
                "injected sequence synchronization failure".into(),
            )
            .into());
        }
        Ok(())
    }

    fn diskann_population_record_layout(&self) -> Option<&dyn DiskANNPopulationRecordLayout> {
        Some(&uqa_storage::key_value::KeyValueDiskANNPopulationRecords)
    }
    fn resource_leases(&self) -> Option<&dyn ResourceLeaseProvider> {
        Some(self)
    }

    fn acknowledge_transaction(
        &self,
        acknowledgement: ReceiptAcknowledgement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.check()?;
        let mut state = self.state.lock();
        let id = acknowledgement.transaction();
        acknowledgement.validate(
            state
                .receipts
                .get(&id.allocation())
                .copied()
                .unwrap_or(CommitStatus::Unknown),
        )?;
        state.acknowledgements.push(acknowledgement);
        if std::mem::take(&mut state.acknowledgement_fault) {
            return Err(
                StorageBackendError::Other("lost receipt acknowledgement reply".into()).into(),
            );
        }
        Ok(())
    }

    fn serializable_coordinator(&self) -> Option<&dyn SerializableCoordinator> {
        Some(self)
    }
    fn identifier_watermark(
        &self,
        namespace: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<u64>> {
        let _workspace = uqa_storage::mvcc::reserve_identifier_workspace(namespace, control)?;
        Ok(self.state.lock().identifiers.get(namespace).copied())
    }

    fn database_id(&self) -> DatabaseId {
        DatabaseId::from_bytes([9; 16])
    }
    fn graph_record_layout(&self) -> Option<&dyn GraphRecordLayout> {
        Some(&uqa_storage::key_value::KeyValueGraphRecords)
    }
    fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: IdentifierRequest,
        control: &StorageReadControl,
    ) -> VersionResult<IdentifierAllocation> {
        let _workspace = request.reserve_workspace(namespace, control)?;
        let mut state = self.state.lock();
        if state.identifier_fault {
            return Err(StorageBackendError::Other("injected identifier failure".into()).into());
        }
        let allocation = request.prepare(state.identifiers.get(namespace).copied())?;
        let observed = match request {
            IdentifierRequest::Observe(value) => Some(value),
            IdentifierRequest::Reserve { .. } => None,
        };
        state
            .identifier_requests
            .push((namespace.to_vec(), observed));
        state
            .identifiers
            .insert(namespace.to_vec(), allocation.watermark());
        Ok(allocation)
    }
    fn allocate_transaction(&self, _: &StorageReadControl) -> VersionResult<StorageTransactionId> {
        let mut state = self.state.lock();
        state.next += 1;
        let id = StorageTransactionId::new(self.database_id(), state.next)?;
        state
            .receipts
            .insert(id.allocation(), CommitStatus::Pending);
        Ok(id)
    }
    fn reclaim_versions(&self, control: &StorageReadControl) -> VersionResult<u64> {
        control.cancellation().check()?;
        self.store.reclaim().map(|count| count as u64)
    }

    fn reclaim_version_prefix(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<u64>> {
        self.store
            .reclaim_prefix(prefix, control)
            .map(|count| Some(count as u64))
    }

    fn reclaim_tombstones(
        &self,
        request: &uqa_storage::mvcc::TombstoneReclamationRequest<'_>,
        control: &StorageReadControl,
    ) -> VersionResult<uqa_storage::mvcc::TombstoneReclamationStep> {
        self.store.reclaim_tombstones(request, control)
    }

    fn snapshot(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Arc<dyn CommittedRecordSnapshot>> {
        let (monitor, adoptions) = {
            let mut state = self.state.lock();
            state.captures += 1;
            (state.monitor, state.adoptions.clone())
        };
        let source = self.store.snapshot()?;
        match monitor {
            Some(monitor) => retain_record_snapshot(
                monitor::MonitoredSnapshot {
                    source,
                    monitor: std::sync::atomic::AtomicU64::new(monitor),
                    adoptions,
                },
                control,
            ),
            None => retain_record_snapshot(source, control),
        }
    }
    fn commit_monitor_version(&self) -> VersionResult<Option<u64>> {
        Ok(self.state.lock().monitor)
    }
    fn commit(
        &self,
        transaction: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> CommitResult {
        let mut state = self.state.lock();
        if state.commit_fault == CommitFault::Reject {
            return Err(VersionError::Storage(StorageBackendError::Other(
                "injected receipt read failure".into(),
            ))
            .into());
        }
        let status = state
            .receipts
            .get(&transaction.allocation())
            .copied()
            .unwrap_or(CommitStatus::Unknown);
        if let Some(receipt) =
            resolve_prepared_receipt(status, transaction, prepared.fingerprint())?
        {
            return Ok(receipt);
        }
        state.attempts.push(prepared.fingerprint());
        state.required_keys = prepared.required_keys().map(<[u8]>::to_vec).collect();
        if state.commit_fault == CommitFault::ConcurrentCommit {
            state.commit_fault = CommitFault::None;
            self.store.commit(
                &[RecordWrite {
                    key: b"concurrent unrelated record",
                    expected: None,
                    value: Some(b"committed"),
                }],
                control,
            )?;
        }
        if state.commit_fault == CommitFault::ReclaimDiskANNMapping {
            state.commit_fault = CommitFault::None;
            let mapping = prepared
                .required_keys()
                .find(|key| key.starts_with(b"\0uqa-diskann-v1\0\x03"))
                .expect("bound stage requires its index mapping")
                .to_vec();
            let mut guard = mapping.clone();
            guard[b"\0uqa-diskann-v1\0".len()] = 7;
            let snapshot = self.store.snapshot()?;
            let keys = [mapping, guard];
            let writes = keys
                .iter()
                .map(|key| RecordWrite {
                    key,
                    expected: snapshot.get(key).map(|record| record.sequence()),
                    value: None,
                })
                .collect::<Vec<_>>();
            self.store.commit(&writes, control)?;
        }
        if state.commit_fault == CommitFault::LoseBeforeCommit {
            state.commit_fault = CommitFault::None;
            return Err(CommitFailure::Indeterminate {
                transaction,
                source: StorageBackendError::Other("injected lost uncommitted response".into()),
            });
        }
        let receipt = CommitReceipt {
            transaction,
            sequence: self.store.commit_prepared(prepared, control)?,
            fingerprint: prepared.fingerprint(),
        };
        // A provider's monitor moves with every commit.
        state.monitor = state.monitor.map(|monitor| monitor + 1);
        state
            .receipts
            .insert(transaction.allocation(), CommitStatus::Committed(receipt));
        if state.commit_fault == CommitFault::CorruptReply {
            state.commit_fault = CommitFault::None;
            let mut invalid = receipt;
            invalid.fingerprint[0] ^= 1;
            return Ok(invalid);
        }
        if state.commit_fault == CommitFault::LoseReply {
            state.commit_fault = CommitFault::None;
            return Err(CommitFailure::Indeterminate {
                transaction,
                source: StorageBackendError::Other("injected lost commit response".into()),
            });
        }
        Ok(receipt)
    }
    fn commit_status(
        &self,
        transaction: StorageTransactionId,
        _: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        Ok(self
            .state
            .lock()
            .receipts
            .get(&transaction.allocation())
            .copied()
            .unwrap_or(CommitStatus::Unknown))
    }
    fn abort(
        &self,
        transaction: StorageTransactionId,
        _: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        let mut state = self.state.lock();
        if state.abort_fault == AbortFault::Reject {
            return Err(StorageBackendError::Other("injected abort failure".into()).into());
        }
        let entry = state
            .receipts
            .entry(transaction.allocation())
            .or_insert(CommitStatus::Unknown);
        if *entry == CommitStatus::Pending {
            *entry = CommitStatus::Aborted;
        }
        let outcome = *entry;
        if state.abort_fault == AbortFault::LoseReply {
            state.abort_fault = AbortFault::None;
            return Err(StorageBackendError::Other("injected lost abort response".into()).into());
        }
        Ok(outcome)
    }
}

#[test]
fn independent_sessions_commit_while_another_retains_private_changes() {
    for ending in ["commit", "rollback", "savepoint"] {
        let persistence = Persistence::new();
        let a = persistence.session(1 << 20);
        let b = a.open_session().unwrap();
        a.begin_transaction().unwrap();
        a.put(b"a", b"first").unwrap();
        a.savepoint("s").unwrap();
        a.put(b"a", b"second").unwrap();
        b.begin_transaction().unwrap();
        b.put(b"b", b"other").unwrap();
        b.commit_transaction().unwrap();
        assert!(a.in_transaction());
        assert_eq!(a.get(b"a").unwrap().unwrap(), b"second");
        assert_eq!(a.get(b"b").unwrap(), None);
        assert_eq!(b.get(b"a").unwrap(), None);
        match ending {
            "commit" => a.commit_transaction().unwrap(),
            "rollback" => a.rollback_transaction().unwrap(),
            _ => {
                a.rollback_to_savepoint("s").unwrap();
                a.commit_transaction().unwrap();
            }
        }
        assert_eq!(b.get(b"b").unwrap().unwrap(), b"other");
        let expected = match ending {
            "commit" => Some(b"second".as_slice()),
            "savepoint" => Some(b"first".as_slice()),
            _ => None,
        };
        assert_eq!(a.get(b"a").unwrap().as_deref(), expected);
    }
}

#[test]
fn conflicts_keep_atomic_changes_private_until_rollback() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = a.open_session().unwrap();
    a.put(b"z", b"initial").unwrap();
    a.begin_transaction().unwrap();
    a.put(b"a", b"private").unwrap();
    a.put(b"z", b"stale").unwrap();
    b.put(b"z", b"winner").unwrap();
    assert!(a.commit_transaction().is_err());
    assert!(a.in_transaction());
    assert!(a.put(b"b", b"sealed").is_err());
    assert_eq!(b.get(b"a").unwrap(), None);
    a.rollback_transaction().unwrap();
    assert_eq!(a.get(b"z").unwrap().unwrap(), b"winner");
    assert_eq!(a.get(b"a").unwrap(), None);
}

#[test]
fn a_lost_commit_reply_retains_the_same_attempt_and_never_reports_rollback() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = a.open_session().unwrap();
    persistence.state.lock().commit_fault = CommitFault::LoseReply;
    let error = a.put(b"a", b"committed").unwrap_err();
    let id = a.pending_commit().unwrap();
    assert_eq!(
        error.commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    let wrapped = StorageBackendError::backend("wrapped provider", error);
    assert_eq!(
        wrapped.commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    assert_eq!(b.get(b"a").unwrap().unwrap(), b"committed");
    let revision = b.change_version().unwrap();
    assert!(a.put(b"b", b"forbidden").is_err());
    let rollback_error = a.rollback_transaction().unwrap_err();
    assert!(
        matches!(rollback_error.commit_outcome(), Some(CommitErrorOutcome::Committed(receipt)) if receipt.transaction == id)
    );
    assert_eq!(a.pending_commit(), Some(id));
    {
        let mut state = persistence.state.lock();
        state.abort_fault = AbortFault::Reject;
        state.commit_fault = CommitFault::Reject;
    }
    assert!(
        matches!(a.rollback_transaction().unwrap_err().commit_outcome(), Some(CommitErrorOutcome::Committed(receipt)) if receipt.transaction == id)
    );
    a.commit_transaction().unwrap();
    assert!(!a.in_transaction());
    assert_eq!(b.change_version().unwrap(), revision);
    assert_eq!(persistence.state.lock().next, 1);
    assert_eq!(b.get(b"b").unwrap(), None);
}

#[test]
fn later_read_or_abort_failures_cannot_erase_an_uncertain_commit_identity() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    persistence.state.lock().commit_fault = CommitFault::LoseReply;
    a.put(b"a", b"committed").unwrap_err();
    let id = a.pending_commit().unwrap();
    {
        let mut state = persistence.state.lock();
        state.commit_fault = CommitFault::Reject;
        state.abort_fault = AbortFault::Reject;
    }
    for error in [
        a.commit_transaction().unwrap_err(),
        a.rollback_transaction().unwrap_err(),
    ] {
        assert_eq!(
            error.commit_outcome(),
            Some(CommitErrorOutcome::Indeterminate(id))
        );
    }
    assert!(a.in_transaction());
    assert!(a.savepoint("forbidden").is_err());
    assert!(a.put(b"b", b"forbidden").is_err());
    persistence.state.lock().commit_fault = CommitFault::None;
    a.commit_transaction().unwrap();
    assert!(!a.in_transaction());
    assert_eq!(persistence.state.lock().next, 1);
    assert_eq!(a.get(b"a").unwrap().unwrap(), b"committed");
    assert_eq!(a.get(b"b").unwrap(), None);
    assert_eq!(
        StorageBackendError::Other("commit outcome is indeterminate".into()).commit_outcome(),
        None
    );
}

#[test]
fn a_mismatched_or_missing_abort_receipt_does_not_claim_the_prepared_changes_committed() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    persistence.state.lock().commit_fault = CommitFault::LoseReply;
    a.put(b"a", b"committed").unwrap_err();
    let id = a.pending_commit().unwrap();
    let original = persistence.state.lock().receipts[&id.allocation()];
    let CommitStatus::Committed(mut receipt) = original else {
        panic!("missing receipt")
    };
    receipt.fingerprint[0] ^= 1;
    persistence
        .state
        .lock()
        .receipts
        .insert(id.allocation(), CommitStatus::Committed(receipt));
    assert_eq!(
        a.rollback_transaction().unwrap_err().commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    assert!(a.in_transaction());
    persistence.state.lock().receipts.remove(&id.allocation());
    assert_eq!(
        a.rollback_transaction().unwrap_err().commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    assert!(a.in_transaction());
    persistence
        .state
        .lock()
        .receipts
        .insert(id.allocation(), original);
    a.commit_transaction().unwrap();
}

#[test]
fn a_mismatched_success_reply_keeps_the_attempt_until_its_correct_receipt_is_resolved() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    persistence.state.lock().commit_fault = CommitFault::CorruptReply;
    let error = a.put(b"a", b"committed").unwrap_err();
    let id = a.pending_commit().unwrap();
    assert_eq!(
        error.commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    assert!(a.in_transaction());
    a.commit_transaction().unwrap();
    assert!(!a.in_transaction());
    assert_eq!(persistence.state.lock().next, 1);
    assert_eq!(a.get(b"a").unwrap().unwrap(), b"committed");
}

#[test]
fn a_lost_abort_reply_resolves_to_a_retained_known_abort_without_further_persistence() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    persistence.state.lock().commit_fault = CommitFault::LoseBeforeCommit;
    a.put(b"a", b"discarded").unwrap_err();
    let id = a.pending_commit().unwrap();
    persistence.state.lock().abort_fault = AbortFault::LoseReply;
    assert_eq!(
        a.rollback_transaction().unwrap_err().commit_outcome(),
        Some(CommitErrorOutcome::Indeterminate(id))
    );
    assert_eq!(
        a.commit_transaction().unwrap_err().commit_outcome(),
        Some(CommitErrorOutcome::Aborted(id))
    );
    {
        let mut state = persistence.state.lock();
        state.abort_fault = AbortFault::Reject;
        state.commit_fault = CommitFault::Reject;
    }
    assert_eq!(
        a.commit_transaction().unwrap_err().commit_outcome(),
        Some(CommitErrorOutcome::Aborted(id))
    );
    a.rollback_transaction().unwrap();
    assert!(!a.in_transaction());
    assert_eq!(a.get(b"a").unwrap(), None);
    assert_eq!(persistence.state.lock().next, 1);
}

#[test]
fn prefix_delete_freezes_visible_keys_and_duplicate_savepoints_resolve_nearest() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = a.open_session().unwrap();
    a.put(b"p/old", b"old").unwrap();
    a.begin_transaction().unwrap();
    a.savepoint("same").unwrap();
    a.put(b"keep", b"first").unwrap();
    a.savepoint("same").unwrap();
    a.put(b"keep", b"second").unwrap();
    a.rollback_to_savepoint("same").unwrap();
    assert_eq!(a.get(b"keep").unwrap().unwrap(), b"first");
    a.release_savepoint("same").unwrap();
    assert_eq!(a.delete_prefix(b"p/").unwrap(), 1);
    b.put(b"p/new", b"other").unwrap();
    a.commit_transaction().unwrap();
    assert_eq!(
        b.scan_prefix_keys_after(b"p/", None, 3).unwrap(),
        vec![b"p/new".to_vec()]
    );
}

#[test]
fn borrowed_private_and_committed_reads_use_no_query_payload_allowance() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    a.put(b"a", b"committed").unwrap();
    a.put(b"c", b"delete").unwrap();
    a.begin_transaction().unwrap();
    a.put(b"b", b"private").unwrap();
    a.delete(b"c").unwrap();
    a.put(b"d", b"tail").unwrap();
    let control = StorageReadControl::with_limit(0);
    let mut keys = Vec::new();
    a.visit_prefix_after(b"", None, 3, &control, &mut |key, _| {
        keys.push(key.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!(keys, vec![b"a", b"b", b"d"]);
    for key in [b"a", b"b"] {
        a.visit_value(key, &control, &mut |value| {
            assert!(value.is_some());
            Ok(())
        })
        .unwrap();
    }
    let mut calls = 0;
    let error = a
        .visit_prefix_after(b"", None, 3, &control, &mut |_, _| {
            calls += 1;
            control.cancellation().cancel();
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(error, StorageBackendError::Cancelled(_)));
    assert_eq!(calls, 1);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn batch_allocation_failure_restores_only_its_private_changes() {
    let persistence = Persistence::new();
    let mut failures = 0;
    let mut successes = 0;
    for headroom in (0_usize..=8192).step_by(64) {
        let a = persistence.session(1 << 20);
        a.begin_transaction().unwrap();
        a.put(b"prior", b"kept").unwrap();
        let mut batch = a.batch();
        batch.put(b"small", b"new").unwrap();
        batch.put(b"large", &[7; 4096]).unwrap();
        let control = a.retention_control();
        let hold = control
            .memory()
            .reserve(control.memory().limit() - control.memory().used() - headroom)
            .unwrap();
        let outcome = batch.commit();
        drop(hold);
        match outcome {
            Ok(()) => {
                successes += 1;
                assert_eq!(a.get(b"small").unwrap().unwrap(), b"new");
            }
            Err(StorageBackendError::Memory(_)) => {
                failures += 1;
                assert_eq!(a.get(b"small").unwrap(), None);
                assert_eq!(a.get(b"large").unwrap(), None);
            }
            Err(error) => panic!("unexpected failure: {error}"),
        }
        assert_eq!(a.get(b"prior").unwrap().unwrap(), b"kept");
        a.rollback_transaction().unwrap();
    }
    assert!(failures > 0 && successes > 0);
}

#[test]
fn read_only_savepoints_preserve_the_snapshot_without_admitting_writes_or_allocations() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = persistence.session(1 << 20);
    b.put(b"row", b"before").unwrap();
    a.begin_read_transaction().unwrap();
    a.savepoint("same").unwrap();
    a.savepoint("same").unwrap();
    b.put(b"row", b"after").unwrap();
    a.rollback_to_savepoint("same").unwrap();
    a.release_savepoint("same").unwrap();
    assert_eq!(a.get(b"row").unwrap().unwrap(), b"before");
    assert!(a.put(b"row", b"forbidden").is_err());
    a.savepoint("after-error").unwrap();
    a.rollback_to_savepoint("same").unwrap();
    a.release_savepoint("same").unwrap();
    assert!(!a.transaction_has_written().unwrap());
    let allocations = persistence.state.lock().next;
    a.commit_transaction().unwrap();
    assert_eq!(persistence.state.lock().next, allocations);
    assert_eq!(a.get(b"row").unwrap().unwrap(), b"after");
}

#[test]
fn sealed_transactions_reject_savepoint_changes_until_the_commit_is_resolved() {
    let persistence = Persistence::new();
    let session = persistence.session(1 << 20);
    session.begin_transaction().unwrap();
    session.savepoint("before").unwrap();
    session.put(b"row", b"private").unwrap();
    persistence.state.lock().commit_fault = CommitFault::Reject;
    assert!(session.commit_transaction().is_err());
    for result in [
        session.savepoint("after"),
        session.rollback_to_savepoint("before"),
        session.release_savepoint("before"),
    ] {
        let error = result.unwrap_err();
        assert!(error.to_string().contains("sealed"), "{error}");
    }
    persistence.state.lock().commit_fault = CommitFault::None;
    session.commit_transaction().unwrap();
    assert_eq!(session.get(b"row").unwrap().unwrap(), b"private");
}

#[test]
fn common_reclamation_preserves_reference_snapshots_and_outcomes() {
    uqa_storage::mvcc::verify_version_reclamation(Persistence::new().as_ref()).unwrap();
}

#[test]
fn commit_preparation_is_private_repeatable_and_still_validates_conflicts() {
    let persistence = Persistence::new();
    let writer = persistence.session(1 << 20);
    let peer = persistence.session(1 << 20);
    writer.put(b"key", b"old").unwrap();
    writer.begin_transaction().unwrap();
    writer.put(b"key", b"prepared").unwrap();
    writer.prepare_transaction_commit().unwrap();
    writer.prepare_transaction_commit().unwrap();
    assert_eq!(
        peer.get(b"key").unwrap().as_deref(),
        Some(b"old".as_slice())
    );
    assert!(writer.put(b"other", b"sealed").is_err());
    peer.put(b"key", b"peer").unwrap();
    assert!(writer.commit_transaction().is_err());
    writer.rollback_transaction().unwrap();
    assert_eq!(
        peer.get(b"key").unwrap().as_deref(),
        Some(b"peer".as_slice())
    );
    writer.begin_transaction().unwrap();
    writer.put(b"key", b"success").unwrap();
    writer.prepare_transaction_commit().unwrap();
    writer.commit_transaction().unwrap();
    assert_eq!(
        peer.get(b"key").unwrap().as_deref(),
        Some(b"success".as_slice())
    );
}
