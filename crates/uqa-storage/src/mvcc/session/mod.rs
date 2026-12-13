//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical Key/Value sessions retain private changes rather than a physical writer.

mod batch;
mod evaluation;
mod multixact;
mod notifications;
mod observed;
mod read;
mod two_phase;
pub use read::RecordRead;
mod retained;
pub use retained::CommittedReadBoundary;
mod sequence_values;
pub use sequence_values::SequencePublicationLease;
mod serializable;
pub use serializable::{
    SerializableReadContext, SerializableSession, SerializableSnapshotCapture,
    SerializableSnapshotOptions, SerializableSnapshotScope,
};
mod transaction;
mod tuple_marks;
mod vector_fields;
pub use vector_fields::VectorFieldGuardMaintenance;

use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard};

use crate::read_control::{KeyValueReadVisitor, StorageReadControl, ValueReadVisitor};
use crate::{
    KeyValueBatch, KeyValueStore, PersistentStorageIdentity, StorageBackendError,
    StorageBackendResult, StorageSessionAffinity,
};

use super::{
    CommitFailure, MergedRecordSnapshot, StorageTransactionId, VersionError, VersionResult,
    VersionedPersistence,
};
use transaction::Transaction;

#[derive(Clone, Copy)]
struct CommittedSequences {
    records: super::CommitSequence,
    catalog: super::CommitSequence,
}

impl CommittedSequences {
    fn from_snapshot(snapshot: &dyn super::CommittedRecordSnapshot) -> Self {
        Self {
            records: snapshot.sequence(),
            catalog: snapshot.catalog_sequence(),
        }
    }
}

/// Retention allowance for one logical session, including private history, savepoints, batches and retained views. Once more than half of it is used, the private changes of a transaction move into sorted runs in encrypted temporary files, so the size of a transaction is bounded by disk; a single value or batch that does not fit in it is still an error.
#[derive(Debug, Clone, Copy)]
pub struct VersionedSessionOptions {
    pub retained_bytes: usize,
}

impl Default for VersionedSessionOptions {
    fn default() -> Self {
        Self {
            retained_bytes: 64 * 1024 * 1024,
        }
    }
}

/// A provider-independent session with pinned reads and conditional atomic publication. Common storage resolves typed index changes before physical admission; SQL isolation and tuple locks remain above this byte-record contract.
pub struct VersionedKeyValueStore {
    affinity: StorageSessionAffinity,
    persistence: Arc<dyn VersionedPersistence>,
    identity: Option<PersistentStorageIdentity>,
    options: VersionedSessionOptions,
    control: StorageReadControl,
    write_cancellation: uqa_core::CancellationToken,
    retained: Option<MergedRecordSnapshot>,
    active: Mutex<Option<Transaction>>,
    observed: Mutex<observed::ObservedWatermarks>,
    /// Record and SQL generations sampled together under the physical commit monitor.
    latest: Mutex<Option<(u64, CommittedSequences)>>,
    completed: Mutex<Option<super::RecordCommitPublication>>,
    tuple_metadata_commits: Mutex<Option<std::ops::RangeInclusive<super::CommitSequence>>>,
    /// Retained readers attribute sequence use to the original completion owner. Savepoints do not undo nontransactional sequence effects.
    sequence_durability: Arc<sequence_values::SequenceDurability>,
    sequence_generation: Option<u64>,
}

impl VersionedKeyValueStore {
    /// Evaluate one provider mutation against the same fixed native record view as its batch. The callback must not reenter this session or complete its batch. Common MVCC owns autocommit, failed-evaluation cleanup and receipt retry; callbacks are never replayed.
    pub fn with_versioned_record_mutation<T>(
        &self,
        operation: impl FnOnce(
            super::StorageMutationOrigin,
            MergedRecordSnapshot,
            &mut dyn KeyValueBatch,
        ) -> StorageBackendResult<T>,
    ) -> StorageBackendResult<T> {
        self.control.check()?;
        self.write(|transaction| {
            let origin = transaction.mutation_origin(&*self.persistence, &self.write_control())?;
            let view = transaction.view()?;
            let mut batch = batch::Batch::new(
                self,
                transaction
                    .serializable_context()
                    .map(SerializableReadContext::id),
            );
            let result = operation(origin, view, &mut batch)?;
            self.control.check()?;
            batch.apply(transaction)?;
            Ok(result)
        })
    }

    /// Reclaim committed history without changing an active transaction or its retained readers. The persistence owner supplies atomic snapshot admission and physical deletion.
    pub fn reclaim_versions(&self) -> StorageBackendResult<u64> {
        self.reclaim_history(crate::StorageReclamation::Database)
    }

    /// Collect committed predecessors in the selected namespaces and retire unreachable index metadata.
    pub fn reclaim_history(&self, scope: crate::StorageReclamation) -> StorageBackendResult<u64> {
        let control = self.write_control();
        VectorFieldGuardMaintenance::run(self, &control)?;
        let removed = match scope {
            crate::StorageReclamation::Database => self.persistence.reclaim_versions(&control),
            crate::StorageReclamation::IndexMaintenance => {
                super::tombstones::reclaim_index_versions(&*self.persistence, &control)
            }
        }
        .map_err(VersionError::into_storage_error)?;
        self.persistence
            .reclaim_diskann_tombstones(&control)
            .map_err(VersionError::into_storage_error)?;
        Ok(removed)
    }

    /// Autonomous watermark visibility follows physical reservations, including reservations made after this session pinned its record snapshot. No write capability is required and no logical transaction is started or finished.
    pub fn identifier_watermark(&self, namespace: &[u8]) -> StorageBackendResult<Option<u64>> {
        self.persistence
            .identifier_watermark(namespace, &self.control)
            .map_err(VersionError::into_storage_error)
    }

    /// Reserve identities without publishing this session's private records. Read-only sessions and unresolved sealed commits cannot allocate; rollback never reclaims a successful reservation.
    pub fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: super::IdentifierRequest,
    ) -> StorageBackendResult<super::IdentifierAllocation> {
        let _active = self.admit_autonomous_write()?;
        self.allocate_admitted_identifiers(namespace, request)
    }

    /// Raise the watermark of `namespace` to at least `value` without reporting it. An allocation reports the current watermark and so is always physical; this answers from a watermark the session has already read when that covers `value`. The admission of an allocation applies either way.
    pub fn observe_identifier(
        &self,
        namespace: &[u8],
        value: u64,
    ) -> StorageBackendResult<super::ObservedIdentifier> {
        let _active = self.admit_autonomous_write()?;
        if self.observed.lock().covers(namespace, value) {
            return Ok(super::ObservedIdentifier::Covered);
        }
        self.allocate_admitted_identifiers(namespace, super::IdentifierRequest::Observe(value))
            .map(|allocation| super::ObservedIdentifier::Observed {
                previous: allocation.previous(),
            })
    }

    /// Admit an identifier allocation: the session can write and its transaction, when it has one, has not been sealed. The guard keeps the transaction from changing while the allocation runs.
    fn admit_autonomous_write(&self) -> StorageBackendResult<MutexGuard<'_, Option<Transaction>>> {
        self.require_mutable_session()?;
        let active = self.active.lock();
        if let Some(transaction) = active.as_ref() {
            transaction
                .writable()
                .map_err(VersionError::into_storage_error)?;
        }
        Ok(active)
    }

    fn allocate_admitted_identifiers(
        &self,
        namespace: &[u8],
        request: super::IdentifierRequest,
    ) -> StorageBackendResult<super::IdentifierAllocation> {
        let allocation = self
            .persistence
            .allocate_identifiers(namespace, request, &self.write_control())
            .map_err(VersionError::into_storage_error)?;
        // A row written with a reserved identity observes it again; the reservation already covers that.
        self.observed
            .lock()
            .record(namespace, allocation.watermark());
        Ok(allocation)
    }

    pub fn new(
        persistence: Arc<dyn VersionedPersistence>,
        identity: Option<PersistentStorageIdentity>,
        options: VersionedSessionOptions,
    ) -> Self {
        Self::new_with_cancellation(
            persistence,
            identity,
            options,
            uqa_core::CancellationToken::new(),
        )
    }

    /// Share the invoking execution's cancellation during autonomous allocation and publication. Retained reads and rollback cleanup keep their independent control, so cancelling a statement cannot prevent its undo.
    pub fn new_with_cancellation(
        persistence: Arc<dyn VersionedPersistence>,
        identity: Option<PersistentStorageIdentity>,
        options: VersionedSessionOptions,
        write_cancellation: uqa_core::CancellationToken,
    ) -> Self {
        Self {
            affinity: StorageSessionAffinity::new(),
            persistence,
            identity,
            options,
            control: StorageReadControl::with_limit(options.retained_bytes),
            write_cancellation,
            retained: None,
            active: Mutex::new(None),
            observed: Mutex::default(),
            latest: Mutex::new(None),
            completed: Mutex::new(None),
            tuple_metadata_commits: Mutex::new(None),
            sequence_durability: Arc::default(),
            sequence_generation: None,
        }
    }

    /// Create an independent logical session with the same persistence and retention limit.
    pub fn new_session(&self) -> Self {
        Self::new(
            Arc::clone(&self.persistence),
            self.identity.clone(),
            self.options,
        )
    }

    /// Keep a separate transaction context and retention budget while inheriting the invoking writer's cancellation.
    pub fn new_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Self {
        Self::new_with_cancellation(
            Arc::clone(&self.persistence),
            self.identity.clone(),
            self.options,
            cancellation.clone(),
        )
    }

    /// Keep an independent writer while sharing the invoking operation's memory allowance. Read/rollback cancellation stays independent so cleanup remains possible after write cancellation.
    pub fn new_controlled_session(&self, control: &StorageReadControl) -> Self {
        let mut session = self.new_session_with_cancellation(control.cancellation());
        session.control = StorageReadControl::new(control.memory(), session.control.cancellation());
        session
    }

    fn require_mutable_session(&self) -> StorageBackendResult<()> {
        if self.retained.is_some() {
            return Err(StorageBackendError::Other(
                "cannot write through a retained read-only session".into(),
            ));
        }
        Ok(())
    }

    fn write_control(&self) -> StorageReadControl {
        StorageReadControl::new(self.control.memory(), &self.write_cancellation)
    }

    /// Native providers certify definition preservation using effects already observed during the physical commit.
    pub fn committed_data_revision(&self) -> Option<crate::CommittedDataRevision> {
        let publication = self.completed_publication()?;
        self.persistence
            .commit_preserves_catalog_definitions(publication.receipt)
            .then(|| crate::CommittedDataRevision::from_publication(publication))
    }

    pub fn options(&self) -> VersionedSessionOptions {
        self.options
    }

    /// Retain the current committed and private boundaries for a compound provider read. Later session mutations, rollback and commit do not advance this view.
    pub fn record_snapshot(&self) -> VersionResult<MergedRecordSnapshot> {
        self.view()
    }

    /// Advance an active transaction to the current committed boundary while retaining and rebasing its evaluated private changes. Retained readers keep their previous boundary; savepoint undo restores its matching private changes and committed base. SQL chooses when its isolation level allows this transition. A sealed commit cannot advance, and failed preparation leaves the active view unchanged.
    pub fn refresh_transaction_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.refresh_snapshot(cancellation, transaction::RefreshVisibility::Records)
    }

    fn refresh_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
        visibility: transaction::RefreshVisibility,
    ) -> StorageBackendResult<()> {
        cancellation.check()?;
        let control = StorageReadControl::new(self.control.memory(), cancellation);
        let mut active = self.active.lock();
        if self.retained.is_some() {
            active.as_ref().ok_or_else(no_transaction)?;
            return Ok(());
        }
        active
            .as_mut()
            .ok_or_else(no_transaction)?
            .refresh(&*self.persistence, &control, visibility)
            .map_err(VersionError::into_storage_error)
    }

    /// Share this session's retention allowance with provider codecs and retained record readers. Creating a control clone does not create another allowance.
    pub fn retention_control(&self) -> StorageReadControl {
        self.control.clone()
    }

    pub fn session_affinity(&self) -> StorageSessionAffinity {
        self.affinity.clone()
    }

    /// Identify a sealed attempt after a failed commit. Retrying `commit_transaction` resubmits only the identical evaluated batch, and never reevaluates application code.
    pub fn pending_commit(&self) -> Option<StorageTransactionId> {
        self.active
            .lock()
            .as_ref()
            .and_then(Transaction::pending_commit)
    }

    /// Identify a retained physical attempt or uncertain logical completion, including an empty/read-only SSI transaction without a write receipt. Completion retries never replay evaluated application work.
    pub fn pending_transaction_completion(&self) -> Option<super::TransactionOutcomeId> {
        self.active
            .lock()
            .as_ref()
            .and_then(Transaction::pending_completion)
    }

    /// Establish the original SSI participant and fixed record boundary before this transaction's first logical access. SQL must call this at its first snapshot-bearing statement, then supply logical observations for every participating access path. Capability presence alone does not enable SQL SSI or fence legacy publishers.
    pub fn establish_serializable_snapshot(&self) -> StorageBackendResult<SerializableReadContext> {
        self.require_mutable_session()?;
        self.active
            .lock()
            .as_mut()
            .ok_or_else(no_transaction)?
            .establish_serializable(&self.persistence, &self.write_control())
            .map_err(VersionError::into_storage_error)
    }

    /// Register a logical write before staging its records. SQL statement/savepoint ownership must encompass both this observation and the evaluated mutation. Retained record readers expose only read observation capability.
    pub fn observe_serializable_write(
        &self,
        predicate: super::SerializablePredicate<'_>,
    ) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        transaction
            .writable()
            .map_err(VersionError::into_storage_error)?;
        let context = transaction.serializable_context().ok_or_else(|| {
            StorageBackendError::Other("no serializable participant in this session".into())
        })?;
        let control = self.write_control();
        context
            .with_graph(&control, |graph| {
                graph.observe_write(context.id(), predicate, &control)
            })
            .map_err(VersionError::into_storage_error)
    }

    fn begin(&self, read_only: bool) -> StorageBackendResult<()> {
        if !read_only {
            self.require_mutable_session()?;
        }
        let mut active = self.active.lock();
        if active.is_some() {
            return Err(StorageBackendError::Other(
                "a KeyValue transaction is already active".into(),
            ));
        }
        *self.completed.lock() = None;
        let transaction = match self.retained.as_ref() {
            Some(view) => Transaction::at_snapshot(view.retain_committed(), true, &self.control),
            None => self
                .capture(read_only)
                .map_err(VersionError::into_storage_error)?,
        };
        if self.retained.is_none() {
            self.sequence_durability.begin()?;
        }
        *active = Some(transaction);
        Ok(())
    }

    /// Begin a transaction at the latest commit and retain the generations it observed.
    fn capture(&self, read_only: bool) -> VersionResult<Transaction> {
        let transaction = Transaction::new(&*self.persistence, read_only, &self.control)?;
        *self.latest.lock() = transaction.captured();
        Ok(transaction)
    }

    fn visible_sequences(&self) -> VersionResult<CommittedSequences> {
        if let Some(view) = &self.retained {
            return Ok(CommittedSequences::from_snapshot(view.committed()));
        }
        if let Some(active) = self.active.lock().as_ref() {
            return Ok(CommittedSequences::from_snapshot(
                &*active.committed_snapshot(),
            ));
        }
        self.latest_sequences(self.persistence.commit_monitor_version()?)
    }

    /// Latest logical revision on a provider whose monitor is safe to read independently of a pinned transaction.
    pub fn catalog_monitor_version(&self) -> VersionResult<Option<u64>> {
        self.persistence
            .commit_monitor_version()?
            .map(|monitor| {
                self.latest_sequences(Some(monitor))
                    .map(|sequences| sequences.catalog.as_u64())
            })
            .transpose()
    }

    fn latest_sequences(&self, monitor: Option<u64>) -> VersionResult<CommittedSequences> {
        if let (Some(monitor), Some((captured, sequences))) = (monitor, *self.latest.lock()) {
            if monitor == captured {
                return Ok(sequences);
            }
        }
        Ok(CommittedSequences::from_snapshot(
            &*self.capture(true)?.committed_snapshot(),
        ))
    }

    fn view(&self) -> VersionResult<MergedRecordSnapshot> {
        self.view_locked(self.active.lock().as_ref())
    }

    fn view_locked(&self, active: Option<&Transaction>) -> VersionResult<MergedRecordSnapshot> {
        if let Some(view) = self.retained.as_ref() {
            return view.try_clone();
        }
        if let Some(transaction) = active {
            transaction.view()
        } else {
            self.capture(true)?.view()
        }
    }

    fn write<T>(
        &self,
        operation: impl FnOnce(&mut Transaction) -> VersionResult<T>,
    ) -> StorageBackendResult<T> {
        self.write_with_receipt(operation).map(|(value, _)| value)
    }

    fn write_with_receipt<T>(
        &self,
        operation: impl FnOnce(&mut Transaction) -> VersionResult<T>,
    ) -> StorageBackendResult<(T, Option<super::CommitReceipt>)> {
        self.require_mutable_session()?;
        let mut active = self.active.lock();
        if let Some(transaction) = active.as_mut() {
            return transaction
                .atomic(operation)
                .map(|value| (value, None))
                .map_err(VersionError::into_storage_error);
        }
        *self.completed.lock() = None;
        let transaction = Transaction::new(&*self.persistence, false, &self.control)
            .map_err(VersionError::into_storage_error)?;
        let result = self.evaluate_autocommit(&mut active, transaction, operation)?;
        active
            .as_mut()
            .expect("retained attempt")
            .commit(&*self.persistence, &self.write_control())?;
        active
            .as_ref()
            .expect("retained attempt")
            .acknowledge_completion(&*self.persistence, &self.control)?;
        let publication = active.as_ref().and_then(Transaction::committed_publication);
        *self.completed.lock() = publication;
        *active = None;
        Ok((result, publication.map(|outcome| outcome.receipt)))
    }

    fn savepoint_action(
        &self,
        operation: impl FnOnce(&mut Transaction) -> VersionResult<()>,
    ) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        transaction
            .unsealed()
            .map_err(VersionError::into_storage_error)?;
        operation(transaction).map_err(VersionError::into_storage_error)
    }
}

impl super::IdentifierAllocator for VersionedKeyValueStore {
    fn identifier_watermark(&self, namespace: &[u8]) -> StorageBackendResult<Option<u64>> {
        Self::identifier_watermark(self, namespace)
    }

    fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: super::IdentifierRequest,
    ) -> StorageBackendResult<super::IdentifierAllocation> {
        Self::allocate_identifiers(self, namespace, request)
    }

    fn observe_identifier(
        &self,
        namespace: &[u8],
        value: u64,
    ) -> StorageBackendResult<super::ObservedIdentifier> {
        Self::observe_identifier(self, namespace, value)
    }
}

impl KeyValueStore for VersionedKeyValueStore {
    fn resource_leases(&self) -> Option<&dyn super::ResourceLeaseProvider> {
        self.persistence.resource_leases()
    }

    fn retention_control(&self) -> Option<StorageReadControl> {
        Some(Self::retention_control(self))
    }

    fn checkpoint_statistics(&self) -> Option<&crate::checkpoints::CheckpointStatistics> {
        self.persistence.checkpoint_statistics()
    }

    fn notification_publications(
        &self,
    ) -> Option<&dyn crate::notifications::NotificationPublicationStore> {
        Some(self)
    }

    fn serializable_session(&self) -> Option<&dyn SerializableSession> {
        self.persistence
            .serializable_coordinator()
            .map(|_| self as &dyn SerializableSession)
    }

    fn two_phase_session(&self) -> Option<&dyn crate::two_phase::TwoPhaseSession> {
        Some(self)
    }

    fn reclaim_version_prefix(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        let _active = self.admit_autonomous_write()?;
        self.persistence
            .reclaim_version_prefix(prefix, control)
            .map_err(VersionError::into_storage_error)
    }

    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        self.finish_reclamation(crate::StorageReclamation::Database)
    }

    fn finish_reclamation(&self, scope: crate::StorageReclamation) -> StorageBackendResult<()> {
        let active = self.active.lock();
        if active.is_some() {
            return Err(StorageBackendError::Other(
                "vacuum requires an inactive logical session".into(),
            ));
        }
        let control = self.write_control();
        let source: Arc<dyn KeyValueStore> =
            Arc::new(self.new_session_with_cancellation(control.cancellation()));
        crate::key_value::KeyValueDiskANNMaintenance::run(&source, &control)?;
        self.reclaim_history(scope).map(|_| ())
    }

    fn write_cancellation(&self) -> Option<uqa_core::CancellationToken> {
        Some(self.write_cancellation.clone())
    }

    fn open_controlled_session(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        control.check()?;
        Ok(Arc::new(self.new_controlled_session(control)))
    }

    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        cancellation.check()?;
        Ok(Arc::new(self.new_session_with_cancellation(cancellation)))
    }

    fn open_retained_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        Ok(Arc::new(self.new_retained_read_session(cancellation)?))
    }

    fn capture_committed_read_boundary(&self) -> StorageBackendResult<Arc<CommittedReadBoundary>> {
        Self::capture_committed_read_boundary(self)
    }

    fn open_read_session_with_private_changes(
        &self,
        boundary: &CommittedReadBoundary,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        Ok(Arc::new(self.new_read_session_with_private_changes(
            boundary,
            cancellation,
        )?))
    }

    fn transaction_model(&self) -> crate::StorageTransactionModel {
        crate::StorageTransactionModel::VersionedConcurrent {
            database: self.persistence.database_id(),
        }
    }

    fn refresh_transaction_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        Self::refresh_transaction_snapshot(self, cancellation)
    }

    fn refresh_sql_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.refresh_snapshot(cancellation, transaction::RefreshVisibility::SQL)
    }

    fn identifier_allocator(&self) -> Option<&dyn super::IdentifierAllocator> {
        Some(self)
    }

    fn tuple_version_marks(&self) -> Option<&dyn super::TupleVersionMarks> {
        Some(self)
    }

    fn multi_xacts(&self) -> Option<&dyn super::MultiXactStore> {
        Some(self)
    }

    fn with_read_view(
        &self,
        operation: &mut crate::key_value::KeyValueReadScope<'_>,
    ) -> StorageBackendResult<()> {
        self.control.check()?;
        let view = self.view().map_err(VersionError::into_storage_error)?;
        operation(&read::RecordRead {
            view: &view,
            database: self.persistence.database_id(),
            control: &self.control,
        })?;
        self.control.check()
    }

    fn with_mutation(
        &self,
        operation: &mut crate::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.evaluate_mutation(operation, None).map(|_| ())
    }

    fn try_with_transaction_mutation(
        &self,
        operation: &mut crate::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<bool> {
        self.try_transaction_mutation(operation)
    }

    fn with_mutation_revision(
        &self,
        prefixes: &[&[u8]],
        operation: &mut crate::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<Option<crate::key_value::KeyValueReadRevision>> {
        self.evaluate_mutation(operation, Some(prefixes))
    }

    fn with_versioned_mutation(
        &self,
        operation: &mut crate::key_value::KeyValueVersionedMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.with_versioned_record_mutation(|origin, view, batch| {
            operation(
                origin,
                &read::RecordRead {
                    view: &view,
                    database: self.persistence.database_id(),
                    control: &self.control,
                },
                batch,
            )
        })
    }

    fn transaction_affinity(&self) -> Option<StorageSessionAffinity> {
        Some(self.session_affinity())
    }

    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        Ok(self.identity.clone())
    }

    fn open_session(&self) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        Ok(Arc::new(self.new_session()))
    }

    fn get(&self, key: &[u8]) -> StorageBackendResult<Option<Vec<u8>>> {
        let mut value = None;
        self.visit_value(key, &self.control, &mut |bytes| {
            value = bytes.map(<[u8]>::to_vec);
            Ok(())
        })?;
        Ok(value)
    }

    fn contains_key(&self, key: &[u8]) -> StorageBackendResult<bool> {
        Ok(self
            .view()
            .and_then(|view| view.metadata(key, &self.control))
            .map_err(VersionError::into_storage_error)?
            .is_some_and(|record| record.live))
    }

    fn contains_prefix_budgeted(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        let mut found = false;
        self.view()
            .map_err(VersionError::into_storage_error)?
            .visit_keys(prefix, None, usize::MAX, control, &mut |_, record| {
                found = record.live;
                Ok(!found)
            })
            .map_err(VersionError::into_storage_error)?;
        Ok(found)
    }

    fn visit_value(
        &self,
        key: &[u8],
        control: &StorageReadControl,
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        self.view()
            .map_err(VersionError::into_storage_error)?
            .visit_value(key, control, &mut |record| {
                visit(record.and_then(|record| record.value)).map_err(VersionError::from)
            })
            .map_err(VersionError::into_storage_error)
    }

    fn visit_value_bounded(
        &self,
        key: &[u8],
        max_bytes: usize,
        control: &StorageReadControl,
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        self.view()
            .map_err(VersionError::into_storage_error)?
            .visit_value_bounded(key, max_bytes, control, &mut |record| {
                visit(record.and_then(|record| record.value)).map_err(VersionError::from)
            })
            .map_err(VersionError::into_storage_error)
    }

    fn visit_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
        control: &StorageReadControl,
        visit: &mut KeyValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        if limit == 0 {
            return Ok(());
        }
        let view = self.view().map_err(VersionError::into_storage_error)?;
        read::visit_live(&view, prefix, after, limit, control, visit)
            .map_err(VersionError::into_storage_error)
    }

    fn put(&self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.write(|transaction| transaction.replace(key, Some(value), &self.control))
    }
    fn delete(&self, key: &[u8]) -> StorageBackendResult<()> {
        self.write(|transaction| transaction.replace(key, None, &self.control))
    }

    fn scan_prefix(&self, prefix: &[u8]) -> StorageBackendResult<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_prefix_after(prefix, None, usize::MAX)
    }

    fn scan_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> StorageBackendResult<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut rows = Vec::new();
        self.visit_prefix_after(prefix, after, limit, &self.control, &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()));
            Ok(())
        })?;
        Ok(rows)
    }

    fn scan_prefix_keys_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> StorageBackendResult<Vec<Vec<u8>>> {
        let mut keys = Vec::new();
        if limit != 0 {
            self.view()
                .map_err(VersionError::into_storage_error)?
                .visit_keys(
                    prefix,
                    after,
                    usize::MAX,
                    &self.control,
                    &mut |key, record| {
                        if record.live {
                            keys.push(key.to_vec());
                        }
                        Ok(keys.len() < limit)
                    },
                )
                .map_err(VersionError::into_storage_error)?;
        }
        Ok(keys)
    }

    fn first_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
    ) -> StorageBackendResult<Option<(Vec<u8>, Vec<u8>)>> {
        Ok(self.scan_prefix_after(prefix, after, 1)?.pop())
    }
    fn delete_prefix(&self, prefix: &[u8]) -> StorageBackendResult<usize> {
        self.write(|transaction| transaction.delete_prefix(prefix, &self.control))
    }
    fn batch(&self) -> Box<dyn KeyValueBatch + '_> {
        let participant = self
            .active
            .lock()
            .as_ref()
            .and_then(Transaction::serializable_context)
            .map(SerializableReadContext::id);
        Box::new(batch::Batch::new(self, participant))
    }
    fn begin_transaction(&self) -> StorageBackendResult<()> {
        self.begin(false)
    }
    fn begin_read_transaction(&self) -> StorageBackendResult<()> {
        self.begin(true)
    }
    fn begin_upgradeable_transaction(&self) -> StorageBackendResult<()> {
        self.begin(self.retained.is_some())
    }
    fn in_transaction(&self) -> bool {
        self.active.lock().is_some()
    }
    fn transaction_has_written(&self) -> StorageBackendResult<bool> {
        Ok(self.active.lock().as_ref().is_some_and(|transaction| {
            transaction.changes.has_written() || transaction.has_derived_changes()
        }))
    }
    fn change_version(&self) -> StorageBackendResult<Option<u64>> {
        Ok(Some(
            self.visible_sequences()
                .map_err(VersionError::into_storage_error)?
                .records
                .as_u64(),
        ))
    }

    fn catalog_change_version(&self) -> StorageBackendResult<Option<u64>> {
        Ok(Some(
            self.visible_sequences()
                .map_err(VersionError::into_storage_error)?
                .catalog
                .as_u64(),
        ))
    }

    fn read_view_revision(
        &self,
    ) -> StorageBackendResult<Option<crate::key_value::KeyValueReadRevision>> {
        let view = self.view().map_err(VersionError::into_storage_error)?;
        Ok(Some(crate::key_value::KeyValueReadRevision::at_snapshot(
            self.persistence.database_id(),
            view.committed(),
            view.private_revision(),
        )))
    }

    fn completed_commit(&self) -> Option<super::CommitReceipt> {
        self.completed_publication().map(|outcome| outcome.receipt)
    }

    fn completed_publication(&self) -> Option<super::RecordCommitPublication> {
        let active = self.active.lock();
        if active.is_some() {
            None
        } else {
            *self.completed.lock()
        }
    }

    fn prepare_transaction_commit(&self) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        transaction.prepare_commit(&*self.persistence, &self.write_control())
    }

    fn commit_transaction(&self) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let sequence_completion = self
            .retained
            .is_none()
            .then(|| self.sequence_durability.close());
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        // A sequence-only reader must synchronize before its logical SSI outcome becomes committed. Ordinary record publication can cover the same prefix itself.
        let synchronized_first = !transaction.has_record_publication();
        if synchronized_first {
            self.synchronize_sequence_values(&self.write_control())
                .map_err(|error| transaction.completion_error(error))?;
        }
        transaction.commit(&*self.persistence, &self.write_control())?;
        if !synchronized_first {
            self.synchronize_sequence_values(&self.control)
                .map_err(|error| transaction.completion_error(error))?;
        }
        active
            .as_ref()
            .expect("completed attempt")
            .acknowledge_completion(&*self.persistence, &self.control)?;
        *self.completed.lock() = active.as_ref().and_then(Transaction::committed_publication);
        *active = None;
        if sequence_completion.is_some() {
            self.sequence_durability.clear();
        }
        Ok(())
    }

    fn rollback_transaction(&self) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let sequence_completion = self
            .retained
            .is_none()
            .then(|| self.sequence_durability.close());
        active
            .as_mut()
            .ok_or_else(no_transaction)?
            .abort(&*self.persistence, &self.control)?;
        self.synchronize_sequence_values(&self.control)
            .map_err(|error| {
                active
                    .as_ref()
                    .expect("completed attempt")
                    .completion_error(error)
            })?;
        active
            .as_ref()
            .expect("completed attempt")
            .acknowledge_completion(&*self.persistence, &self.control)?;
        *self.completed.lock() = None;
        *active = None;
        if sequence_completion.is_some() {
            self.sequence_durability.clear();
        }
        Ok(())
    }

    fn savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.savepoint_action(|transaction| transaction.savepoint(name, &self.control))
    }
    fn release_savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.savepoint_action(|transaction| transaction.release(name))
    }
    fn rollback_to_savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.savepoint_action(|transaction| transaction.rollback_to(name, &self.control))
    }
}

fn no_transaction() -> StorageBackendError {
    StorageBackendError::Other("no active KeyValue transaction".into())
}

fn commit_error(error: CommitFailure) -> StorageBackendError {
    match error {
        CommitFailure::Rejected(error) => error.into_storage_error(),
        error @ CommitFailure::Indeterminate { .. } => StorageBackendError::backend("MVCC", error),
    }
}
