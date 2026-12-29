//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

mod origin;
mod refresh;
pub(super) use refresh::RefreshVisibility;
mod requirements;
mod serializable;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use uqa_core::memory::BudgetedVec;

use crate::mvcc::commit::RecordWriteKind;
use crate::mvcc::graph::OwnedGraphMutation;
use crate::mvcc::key::RecordKey;
use crate::mvcc::populations::OwnedPopulationMutation;
use crate::mvcc::private_index::PrivateIndex;
use crate::mvcc::vector::{OwnedVectorMutation, VectorInputs};
use crate::mvcc::{
    CommitErrorOutcome, CommitFailure, CommitSequence, CommitStatus, CommittedRecordSnapshot,
    MergedRecordSnapshot, PreparedRecordCommit, PreparedRecordWrite, PrivateRecordChanges,
    RecordMetadata, SharedRecordValue, StorageTransactionId, VersionError, VersionResult,
    VersionedPersistence,
};
use crate::read_control::StorageReadControl;
use crate::{StorageBackendError, StorageSavepointId};
use requirements::Requirements;

struct Savepoint {
    name: BudgetedVec<u8>,
    id: StorageSavepointId,
    graph_position: usize,
    vector: VectorInputs,
    population_position: usize,
    requirement_position: usize,
    committed: Arc<dyn CommittedRecordSnapshot>,
    changes: PrivateRecordChanges,
    index: PrivateIndex,
    serializable: Option<crate::mvcc::SerializableWriteMark>,
    notification: Option<Arc<crate::mvcc::notifications::NotificationEffect>>,
}

pub(super) struct Transaction {
    committed: Arc<dyn CommittedRecordSnapshot>,
    pub(super) retention_identity: Option<Arc<()>>,
    pub(super) changes: PrivateRecordChanges,
    index: PrivateIndex,
    read_only: bool,
    pub(super) allocation: Option<StorageTransactionId>,
    receipt_owner: Option<crate::mvcc::RetainedTransactionAllocation>,
    mutation_revision: u64,
    abort_only: bool,
    prepared: Option<PreparedRecordCommit>,
    materialized: Option<PreparedRecordCommit>,
    graph: BudgetedVec<OwnedGraphMutation>,
    vector: VectorInputs,
    populations: BudgetedVec<OwnedPopulationMutation>,
    requirements: Requirements,
    outcome: Option<CommitErrorOutcome>,
    previous_catalog: Option<CommitSequence>,
    savepoints: BudgetedVec<Savepoint>,
    serializable: Option<super::SerializableReadContext>,
    completion: Option<crate::mvcc::TransactionOutcome>,
    notification: Option<Arc<crate::mvcc::notifications::NotificationEffect>>,
}

impl Transaction {
    pub(super) fn committed_snapshot(&self) -> Arc<dyn CommittedRecordSnapshot> {
        Arc::clone(&self.committed)
    }

    pub(super) fn has_record_publication(&self) -> bool {
        self.allocation.is_some()
            || self.changes.has_written()
            || self.has_derived_changes()
            || self.notification.is_some()
    }

    pub(super) fn committed_publication(&self) -> Option<crate::mvcc::RecordCommitPublication> {
        match self.outcome {
            Some(CommitErrorOutcome::Committed(receipt)) => {
                Some(crate::mvcc::RecordCommitPublication {
                    receipt,
                    previous_catalog: self.previous_catalog,
                })
            }
            _ => None,
        }
    }

    pub(super) fn new(
        persistence: &dyn VersionedPersistence,
        read_only: bool,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let mut transaction = Self::at_snapshot(persistence.snapshot(control)?, read_only, control);
        transaction.changes = PrivateRecordChanges::with_revision_scope(
            control.memory(),
            persistence.private_revision_scope(),
        );
        transaction.index = PrivateIndex::new(persistence.private_record_index_layout());
        Ok(transaction)
    }

    /// The monitor and both generations must describe the same committed snapshot.
    pub(super) fn captured(&self) -> Option<(u64, super::CommittedSequences)> {
        self.committed.commit_monitor().map(|monitor| {
            (
                monitor,
                super::CommittedSequences::from_snapshot(&*self.committed),
            )
        })
    }

    pub(super) fn at_snapshot(
        committed: Arc<dyn CommittedRecordSnapshot>,
        read_only: bool,
        control: &StorageReadControl,
    ) -> Self {
        Self {
            committed,
            retention_identity: None,
            changes: PrivateRecordChanges::new(control.memory()),
            index: PrivateIndex::default(),
            read_only,
            allocation: None,
            receipt_owner: None,
            mutation_revision: 0,
            abort_only: false,
            prepared: None,
            materialized: None,
            graph: BudgetedVec::new(control.memory()),
            vector: VectorInputs::new(control.memory()),
            populations: BudgetedVec::new(control.memory()),
            requirements: Requirements::new(control.memory()),
            outcome: None,
            previous_catalog: None,
            savepoints: BudgetedVec::new(control.memory()),
            serializable: None,
            completion: None,
            notification: None,
        }
    }

    pub(super) fn stage_notification(
        &mut self,
        effect: Arc<crate::mvcc::notifications::NotificationEffect>,
    ) -> VersionResult<()> {
        if self
            .notification
            .as_ref()
            .is_some_and(|current| current.same_publication(&effect))
        {
            return Ok(());
        }
        self.unsealed()?;
        self.notification = Some(effect);
        Ok(())
    }

    pub(super) fn view(&self) -> VersionResult<MergedRecordSnapshot> {
        let mut view =
            MergedRecordSnapshot::new(Arc::clone(&self.committed), self.changes.snapshot()?)
                .with_serializable(self.serializable.clone());
        view.index.clone_from(&self.index.root);
        Ok(view)
    }

    pub(super) fn view_at(
        &self,
        committed: Arc<dyn CommittedRecordSnapshot>,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> VersionResult<MergedRecordSnapshot> {
        if self.committed.sequence() == committed.sequence() {
            return self.view();
        }
        let private = self.index.snapshot_at(
            &self.changes,
            self.committed.as_ref(),
            committed.as_ref(),
            persistence,
            control,
        )?;
        // The private search index is derived from the command's newer base.
        Ok(MergedRecordSnapshot::new(committed, private)
            .with_serializable(self.serializable.clone()))
    }

    pub(super) fn writable(&self) -> VersionResult<()> {
        if self.read_only {
            return Err(StorageBackendError::Other(
                "cannot write in a read-only KeyValue transaction".into(),
            )
            .into());
        }
        self.unsealed()
    }

    pub(super) fn unsealed(&self) -> VersionResult<()> {
        if self.prepared.is_some()
            || self.completion.is_some()
            || self.outcome.is_some()
            || self.abort_only
        {
            return Err(VersionError::TransactionSealed);
        }
        Ok(())
    }

    pub(super) fn replace(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.write_record(key, value, RecordWriteKind::Canonical, control)
    }

    pub(super) fn write_record(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
        kind: RecordWriteKind,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let Some((previous, kind)) = self.record_condition(key, value.is_none(), kind, control)?
        else {
            return Ok(());
        };
        let write = PreparedRecordWrite::copy_bytes(key, previous.revision, value, control)?
            .with_kind(kind);
        self.stage_record(write, previous.live, control)
    }

    pub(super) fn write_shared_record(
        &mut self,
        key: &RecordKey,
        value: Option<&SharedRecordValue>,
        kind: RecordWriteKind,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let condition = self.record_condition(key.bytes(), value.is_none(), kind, control)?;
        self.apply_shared_record(key, value, condition, control)
    }

    pub(super) fn apply_shared_record(
        &mut self,
        key: &RecordKey,
        value: Option<&SharedRecordValue>,
        condition: Option<(RecordMetadata, RecordWriteKind)>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let Some((previous, kind)) = condition else {
            return Ok(());
        };
        let write =
            PreparedRecordWrite::from_shared(key.clone(), previous.revision, value.cloned())
                .with_kind(kind);
        self.stage_record(write, previous.live, control)
    }

    /// Write a canonical record at a key that never had one. Such a key has no committed revision, so the write expects none and reads none. A change this transaction already made to the key is in its overlay, and the write then takes its condition from there as any other does.
    pub(super) fn write_unused_record(
        &mut self,
        key: &RecordKey,
        value: &SharedRecordValue,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        if self.changes.write_kind(key.bytes(), control)?.is_some() {
            return self.write_shared_record(key, Some(value), RecordWriteKind::Canonical, control);
        }
        self.writable()?;
        // An unused-key promise does not read the prior revision. If the caller broke that promise, a later requirement must still detect the inconsistent private condition.
        self.requirements.invalidate_view(key.bytes());
        let write = PreparedRecordWrite::from_shared(key.clone(), None, Some(value.clone()))
            .with_kind(RecordWriteKind::Canonical);
        self.stage_record(write, false, control)
    }

    pub(super) fn write_with_retained_source(
        &mut self,
        key: &RecordKey,
        value: &SharedRecordValue,
        source: Arc<dyn crate::key_value::KeyValueRead + Send + Sync>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let (previous, kind) = self
            .record_condition(key.bytes(), false, RecordWriteKind::Canonical, control)?
            .expect("metadata replacement is a write");
        let write =
            PreparedRecordWrite::from_shared(key.clone(), previous.revision, Some(value.clone()))
                .with_kind(kind);
        let next = self.index.updated(&write, previous.live, control)?;
        self.changes
            .apply_with_retained_source(write, source, control)?;
        self.index = next;
        Ok(())
    }

    fn stage_record(
        &mut self,
        write: PreparedRecordWrite,
        live: bool,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let next = self.index.updated(&write, live, control)?;
        self.changes.apply_owned(&[write], control)?;
        self.index = next;
        Ok(())
    }

    fn record_condition(
        &self,
        key: &[u8],
        deleted: bool,
        kind: RecordWriteKind,
        control: &StorageReadControl,
    ) -> VersionResult<Option<(RecordMetadata, RecordWriteKind)>> {
        self.writable()?;
        let private = self.changes.write_metadata(key, control)?;
        let record = if let Some((metadata, _)) = private {
            Some(metadata)
        } else {
            self.committed.metadata(key, control)?
        };
        Ok(Self::condition_from_metadata(
            record,
            private.map(|(_, kind)| kind),
            deleted,
            kind,
        ))
    }

    pub(super) fn condition_from_metadata(
        record: Option<RecordMetadata>,
        previous: Option<RecordWriteKind>,
        deleted: bool,
        kind: RecordWriteKind,
    ) -> Option<(RecordMetadata, RecordWriteKind)> {
        let record = record.unwrap_or(RecordMetadata {
            revision: None,
            live: false,
        });
        if deleted
            && !record.live
            && matches!(
                kind,
                RecordWriteKind::Canonical | RecordWriteKind::GraphPreview
            )
        {
            return None;
        }
        Some((record, Self::effective_record_kind(previous, deleted, kind)))
    }

    fn record_kind(
        &self,
        key: &[u8],
        deleted: bool,
        kind: RecordWriteKind,
        control: &StorageReadControl,
    ) -> VersionResult<RecordWriteKind> {
        if matches!(
            kind,
            RecordWriteKind::Canonical | RecordWriteKind::GraphCache
        ) || (kind == RecordWriteKind::DiskANNOrigin && deleted)
        {
            return Ok(kind);
        }
        Ok(Self::effective_record_kind(
            self.changes.write_kind(key, control)?,
            deleted,
            kind,
        ))
    }

    fn effective_record_kind(
        previous: Option<RecordWriteKind>,
        deleted: bool,
        kind: RecordWriteKind,
    ) -> RecordWriteKind {
        if kind == RecordWriteKind::GraphPreview {
            // A later preview must retain an earlier explicit replacement or canonical write to the same private record.
            previous.unwrap_or(kind)
        } else if matches!(
            kind,
            RecordWriteKind::Occurrence
                | RecordWriteKind::OccurrenceCache
                | RecordWriteKind::IVFPreview
                | RecordWriteKind::HNSWPreview
                | RecordWriteKind::Marker
                | RecordWriteKind::StatisticsMaintenance
                | RecordWriteKind::ModelCounter
                | RecordWriteKind::VectorSum
                | RecordWriteKind::IdempotentDelete
                | RecordWriteKind::DiskANNOrigin
                | RecordWriteKind::DiskANNPopulationPreview
        ) && !(kind == RecordWriteKind::DiskANNOrigin && deleted)
            && previous == Some(RecordWriteKind::Canonical)
        {
            RecordWriteKind::Canonical
        } else {
            kind
        }
    }

    pub(super) fn graph_mutation(&mut self, mutation: &OwnedGraphMutation) -> VersionResult<()> {
        self.writable()?;
        self.graph.push(mutation.clone())?;
        Ok(())
    }

    pub(super) fn has_derived_changes(&self) -> bool {
        !self.graph.is_empty()
            || !self.vector.is_empty()
            || !self.populations.is_empty()
            || !self.requirements.is_empty()
    }

    pub(super) fn population_mutation(
        &mut self,
        mutation: &OwnedPopulationMutation,
    ) -> VersionResult<()> {
        self.writable()?;
        self.populations.push(mutation.clone())?;
        Ok(())
    }

    pub(super) fn write_observed(
        &mut self,
        key: &RecordKey,
        value: &SharedRecordValue,
        expected: CommitSequence,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.require_observed(key, expected, control)?;
        let write =
            PreparedRecordWrite::from_shared(key.clone(), Some(expected), Some(value.clone()));
        let live = self.index.selects(key.bytes())
            && self
                .view()?
                .metadata(key.bytes(), control)?
                .is_some_and(|row| row.live);
        self.stage_record(write, live, control)
    }

    pub(super) fn vector_mutation(
        &mut self,
        mutation: &OwnedVectorMutation,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.writable()?;
        self.vector.push(mutation, control)?;
        Ok(())
    }

    pub(super) fn delete_prefix(
        &mut self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<usize> {
        self.delete_prefix_kind(prefix, RecordWriteKind::Canonical, control)
    }

    pub(super) fn fence_record(
        &mut self,
        key: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.writable()?;
        let record = self.view()?.get(key, control)?;
        let value = record.as_ref().and_then(|record| record.value());
        let write = PreparedRecordWrite::copy_bytes(
            key,
            record
                .as_ref()
                .and_then(crate::mvcc::VisibleRecord::original_revision),
            value,
            control,
        )?;
        self.stage_record(write, value.is_some(), control)
    }

    pub(super) fn delete_prefix_kind(
        &mut self,
        prefix: &[u8],
        kind: RecordWriteKind,
        control: &StorageReadControl,
    ) -> VersionResult<usize> {
        self.writable()?;
        let mut count = 0;
        let view = self.view()?;
        view.visit_keys(prefix, None, usize::MAX, control, &mut |key, record| {
            if record.live {
                // The cursor already supplies the original condition; do not reenter a provider read while its cursor is borrowed.
                let kind = self.record_kind(key, true, kind, control)?;
                let write = PreparedRecordWrite::copy_bytes(key, record.revision, None, control)?
                    .with_kind(kind);
                self.stage_record(write, true, control)?;
                count += 1;
            }
            Ok(true)
        })?;
        Ok(count)
    }

    pub(super) fn atomic<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> VersionResult<T>,
    ) -> VersionResult<T> {
        self.writable()?;
        let id = StorageSavepointId::allocate();
        self.changes.savepoint(id)?;
        let index = self.index.clone();
        let graph_position = self.graph.len();
        let vector = self.vector.clone();
        let population_position = self.populations.len();
        let requirement_position = self.requirements.len();
        let notification = self.notification.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| operation(self)));
        if !matches!(&result, Ok(Ok(_))) {
            self.changes.rollback_to_savepoint(id)?;
            self.index = index;
            truncate_retained(&mut self.graph, graph_position);
            self.vector = vector;
            truncate_retained(&mut self.populations, population_position);
            self.requirements.truncate(requirement_position);
            self.notification = notification;
        }
        self.changes.release_savepoint(id)?;
        match result {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(super) fn savepoint(
        &mut self,
        name: &str,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let mut owned = BudgetedVec::new(control.memory());
        owned.extend_from_slice(name.as_bytes())?;
        self.savepoints.reserve(1)?;
        let id = StorageSavepointId::allocate();
        let serializable = self.serializable_mark(control)?;
        self.changes.savepoint(id)?;
        self.savepoints.push(Savepoint {
            name: owned,
            id,
            graph_position: self.graph.len(),
            vector: self.vector.clone(),
            population_position: self.populations.len(),
            requirement_position: self.requirements.len(),
            committed: Arc::clone(&self.committed),
            changes: self.changes.share_owner(),
            index: self.index.clone(),
            serializable,
            notification: self.notification.clone(),
        })?;
        Ok(())
    }

    fn savepoint_position(&self, name: &str) -> VersionResult<usize> {
        self.savepoints
            .iter()
            .rposition(|savepoint| &*savepoint.name == name.as_bytes())
            .ok_or_else(|| {
                StorageBackendError::Other(format!("unknown KeyValue savepoint `{name}`")).into()
            })
    }

    pub(super) fn release(&mut self, name: &str) -> VersionResult<()> {
        let position = self.savepoint_position(name)?;
        for savepoint in self.savepoints[position..].iter().rev() {
            savepoint.changes.release_savepoint(savepoint.id)?;
        }
        truncate_retained(&mut self.savepoints, position);
        Ok(())
    }

    pub(super) fn rollback_to(
        &mut self,
        name: &str,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let position = self.savepoint_position(name)?;
        if let Some(context) = self.serializable.clone() {
            let mark =
                self.savepoints[position]
                    .serializable
                    .ok_or(VersionError::InvalidEncoding(
                        "serializable savepoint has no write mark",
                    ))?;
            context.with_graph(control, |graph| {
                graph.rollback_writes(mark)?;
                self.restore_savepoint(position)
            })
        } else {
            self.restore_savepoint(position)
        }
    }

    fn restore_savepoint(&mut self, position: usize) -> VersionResult<()> {
        let savepoint = &self.savepoints[position];
        savepoint.changes.rollback_to_savepoint(savepoint.id)?;
        self.changes = savepoint.changes.share_owner();
        self.index.clone_from(&savepoint.index);
        self.committed = Arc::clone(&savepoint.committed);
        self.notification.clone_from(&savepoint.notification);
        truncate_retained(&mut self.graph, self.savepoints[position].graph_position);
        self.vector = self.savepoints[position].vector.clone();
        truncate_retained(
            &mut self.populations,
            self.savepoints[position].population_position,
        );
        self.requirements
            .truncate(self.savepoints[position].requirement_position);
        self.savepoints.truncate(position + 1);
        Ok(())
    }

    pub(super) fn prepare_commit(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> crate::StorageBackendResult<()> {
        if self.abort_only {
            return Err(VersionError::TransactionSealed.into_storage_error());
        }
        if self
            .seal_publication(persistence, control)
            .map_err(VersionError::into_storage_error)?
            .is_some()
        {
            self.prepare_effects(persistence, control)
                .map_err(VersionError::into_storage_error)?;
        }
        Ok(())
    }

    fn commit_records(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> Result<(), CommitFailure> {
        match self.outcome {
            Some(CommitErrorOutcome::Committed(_)) => return Ok(()),
            Some(CommitErrorOutcome::Aborted(transaction)) => {
                return Err(VersionError::AlreadyAborted(transaction).into())
            }
            None | Some(CommitErrorOutcome::Indeterminate(_)) => {}
        }
        let Some(_) = self.seal_publication(persistence, control)? else {
            return Ok(());
        };
        loop {
            self.prepare_publication_effects(persistence, control)?;
            if self.publish_records(persistence, control)? {
                return Ok(());
            }
        }
    }

    /// Freeze the evaluated batch once. A previously issued mutation origin must resolve its allocation even if every record was undone.
    fn seal_publication(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> VersionResult<Option<StorageTransactionId>> {
        if self.prepared.is_none() {
            self.prepared = Some(self.prepare(control)?);
        }
        let prepared = self.prepared.as_ref().expect("prepared once");
        if prepared.is_empty()
            && prepared.graph.is_none()
            && prepared.vector.is_none()
            && prepared.populations.is_none()
            && prepared.notification.is_none()
            && !prepared.has_requirements()
            && self.allocation.is_none()
        {
            return Ok(None);
        }
        self.ensure_allocation(persistence, control)?;
        Ok(self.allocation)
    }

    fn prepare_publication_effects(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> Result<(), CommitFailure> {
        self.prepare_effects(persistence, control).map_err(|error| {
            self.retain_uncertain_outcome(
                self.allocation.expect("sealed publication"),
                error.into(),
            )
        })
    }

    /// One physical attempt. False permits only re-preparation of derived effects after an authoritative snapshot rejection; no evaluated user changes are replayed.
    pub(super) fn resolved_records(&self) -> &PreparedRecordCommit {
        self.materialized
            .as_ref()
            .or(self.prepared.as_ref())
            .expect("prepared once")
    }

    fn publish_records(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> Result<bool, CommitFailure> {
        let allocation = self.allocation.expect("sealed publication");
        let prepared = self.resolved_records();
        #[cfg(feature = "test-support")]
        let published = crate::test_support::commit(allocation, || {
            persistence.commit_with_catalog_revision(allocation, prepared, control)
        });
        #[cfg(not(feature = "test-support"))]
        let published = persistence.commit_with_catalog_revision(allocation, prepared, control);
        match published {
            Ok(publication)
                if publication.receipt.transaction == allocation
                    && publication.receipt.fingerprint == prepared.fingerprint() =>
            {
                self.previous_catalog = publication.previous_catalog;
                self.outcome = Some(CommitErrorOutcome::Committed(publication.receipt));
                Ok(true)
            }
            Ok(_) => {
                self.outcome = Some(CommitErrorOutcome::Indeterminate(allocation));
                Err(self.retain_uncertain_outcome(allocation, VersionError::CommitMismatch.into()))
            }
            Err(CommitFailure::Rejected(VersionError::CommitSnapshotChanged {
                expected,
                actual,
            })) if prepared.resolved_at == Some(expected) && expected != actual => {
                self.materialized = None;
                Ok(false)
            }
            Err(CommitFailure::Rejected(VersionError::TransactionFinished)) => {
                self.outcome = Some(CommitErrorOutcome::Aborted(allocation));
                Err(VersionError::AlreadyAborted(allocation).into())
            }
            Err(error) => Err(self.retain_uncertain_outcome(allocation, error)),
        }
    }

    fn prepare(&self, control: &StorageReadControl) -> VersionResult<PreparedRecordCommit> {
        self.changes
            .prepare(control)?
            .with_requirements(&self.requirements, control)?
            .with_graph_effects(self.committed.sequence(), &self.graph, control)?
            .with_vector_effects(self.committed.sequence(), &self.vector, control)?
            .with_population_effects(self.committed.sequence(), &self.populations, control)
            .map(|prepared| {
                prepared
                    .with_notification_effect(self.notification.as_ref())
                    .with_reclamation_epoch(self.committed.reclamation_epoch())
            })
    }

    fn prepare_effects(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        use crate::mvcc::resolution::{self, ResolutionMode};
        control.cancellation().check()?;
        let prepared = self.prepared.as_ref().expect("prepared once");
        if resolution::has_effects(prepared) && self.materialized.is_none() {
            self.materialized = resolution::resolve(
                prepared,
                &*self.committed,
                &persistence.snapshot(control)?,
                persistence,
                ResolutionMode::Publication,
                control,
            )?;
        }
        Ok(())
    }

    fn retain_uncertain_outcome(
        &mut self,
        transaction: StorageTransactionId,
        error: CommitFailure,
    ) -> CommitFailure {
        match error {
            CommitFailure::Indeterminate { source, .. } => {
                self.outcome = Some(CommitErrorOutcome::Indeterminate(transaction));
                CommitFailure::Indeterminate {
                    transaction,
                    source,
                }
            }
            CommitFailure::Rejected(error)
                if matches!(self.outcome, Some(CommitErrorOutcome::Indeterminate(_))) =>
            {
                CommitFailure::Indeterminate {
                    transaction,
                    source: error.into_storage_error(),
                }
            }
            error @ CommitFailure::Rejected(_) => error,
        }
    }

    fn abort_records(
        &mut self,
        persistence: &dyn VersionedPersistence,
        control: &StorageReadControl,
    ) -> Result<(), CommitFailure> {
        match self.outcome {
            Some(CommitErrorOutcome::Committed(receipt)) => {
                return Err(VersionError::AlreadyCommitted(receipt).into())
            }
            Some(CommitErrorOutcome::Aborted(_)) => return Ok(()),
            None | Some(CommitErrorOutcome::Indeterminate(_)) => {}
        }
        let Some(id) = self.allocation else {
            return Ok(());
        };
        #[cfg(feature = "test-support")]
        let aborted = crate::test_support::abort(id, || persistence.abort(id, control));
        #[cfg(not(feature = "test-support"))]
        let aborted = persistence.abort(id, control);
        let status = aborted.map_err(|error| self.retain_uncertain_outcome(id, error.into()))?;
        match status {
            CommitStatus::Aborted => {
                self.outcome = Some(CommitErrorOutcome::Aborted(id));
                Ok(())
            }
            CommitStatus::Committed(receipt) => {
                if receipt.transaction != id
                    || self
                        .prepared
                        .as_ref()
                        .is_none_or(|prepared| receipt.fingerprint != prepared.fingerprint())
                {
                    self.outcome = Some(CommitErrorOutcome::Indeterminate(id));
                    return Err(
                        self.retain_uncertain_outcome(id, VersionError::CommitMismatch.into())
                    );
                }
                self.outcome = Some(CommitErrorOutcome::Committed(receipt));
                Err(VersionError::AlreadyCommitted(receipt).into())
            }
            CommitStatus::Unknown | CommitStatus::Pending => {
                self.outcome = Some(CommitErrorOutcome::Indeterminate(id));
                Err(self.retain_uncertain_outcome(id, VersionError::UnknownTransaction.into()))
            }
        }
    }
}

/// Release an empty mutation or savepoint buffer without allocating during undo. Nonempty buffers retain their original allowance and surviving evaluated inputs.
fn truncate_retained<T>(values: &mut BudgetedVec<T>, len: usize) {
    if len == 0 {
        *values = BudgetedVec::new(values.budget());
    } else {
        values.truncate(len);
    }
}
