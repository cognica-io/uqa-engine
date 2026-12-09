//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independently staged immutable reads belong to their selecting private metadata replacement.

use super::{
    Change, PrivateRecordChanges, PrivateRecordRevision, PrivateRecordSnapshot, RecordKey,
};
use crate::key_value::KeyValueRead;
use crate::mvcc::{PreparedRecordWrite, VersionError, VersionResult};
use crate::read_control::StorageReadControl;
use std::sync::Arc;
use uqa_core::memory::{BudgetedSharedMap, BudgetedSharedMapSnapshot};

#[derive(Clone)]
pub(super) struct Source(Arc<dyn KeyValueRead + Send + Sync>);

impl uqa_core::memory::ObserveAllocations for Source {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        // The native provider owns its database pages. The selecting write retains the read handle.
        let handle = self.0.as_ref();
        if observer.shared_owner(handle)? {
            observer.allocation(size_of_val(handle), size_of_val(handle))?;
        }
        Ok(())
    }
}

pub(super) type Sources = BudgetedSharedMap<RecordKey, Option<Source>>;
pub(super) type RetainedSources = BudgetedSharedMapSnapshot<RecordKey, Option<Source>>;

impl PrivateRecordChanges {
    pub(in crate::mvcc) fn apply_with_retained_source(
        &self,
        write: PreparedRecordWrite,
        source: Arc<dyn KeyValueRead + Send + Sync>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.check()?;
        source.control().check()?;
        if write.value().is_none() {
            return Err(VersionError::InvalidEncoding(
                "retained metadata is deleted",
            ));
        }
        let mut state = self.owner.state.lock();
        if let Some(previous) = state
            .change(write.key(), control)?
            .filter(|previous| previous.expected() != write.expected())
        {
            return Err(VersionError::WriteConflict {
                mutation: 0,
                expected: write.expected(),
                actual: previous.expected(),
            });
        }
        state.make_room(control)?;
        let resident = super::replaced_resident(&state.records, state.resident, &write);
        let identity = PrivateRecordRevision::allocate()?;
        let scopes = state
            .policy
            .scopes()
            .map(|scopes| scopes.with_writes([write.key()], identity, None, control))
            .transpose()?;
        let key = write.shared_key();
        let records = state
            .records
            .with_insert(key.clone(), Change::new(write, identity))?;
        let mut sources = state.source_writes();
        sources.try_insert(key, Some(Source(source)))?;
        control.check()?;
        state.records = records;
        state.sources = sources.snapshot();
        state.policy.restore_scopes(scopes);
        state.resident = resident;
        state.revision = Some(identity);
        Ok(())
    }

    /// Command refresh may rebase committed preconditions. Keep only sources whose selecting bytes survive unchanged; prior snapshots/savepoints retain their own roots.
    pub(in crate::mvcc) fn inherit_retained_sources(
        &self,
        previous: &PrivateRecordChanges,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.check()?;
        let (previous_records, previous_runs, previous_sources) = {
            let previous = previous.owner.state.lock();
            if previous.sources.is_empty() {
                return Ok(());
            }
            (
                previous.records.clone(),
                previous.runs.clone(),
                previous.sources.clone(),
            )
        };
        let mut state = self.owner.state.lock();
        let mut sources = state.source_writes();
        for (key, source) in &previous_sources {
            control.check()?;
            let Some(source) = source else { continue };
            let original =
                super::tiers::lookup(&previous_records, &previous_runs, key.bytes(), control)?
                    .ok_or(VersionError::InvalidEncoding(
                        "retained source has no selecting write",
                    ))?
                    .write(control)?;
            let current = state
                .change(key.bytes(), control)?
                .map(|current| current.write(control))
                .transpose()?;
            if current.is_some_and(|current| current.value() == original.value()) {
                sources.try_insert(key.clone(), Some(source.clone()))?;
            }
        }
        control.check()?;
        state.sources = sources.snapshot();
        Ok(())
    }
}

impl PrivateRecordSnapshot {
    pub(in crate::mvcc) fn retained_source(
        &self,
        key: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<Arc<dyn KeyValueRead + Send + Sync>>> {
        control.check()?;
        let source = self
            .sources
            .get(key)
            .and_then(Option::as_ref)
            .map(|source| Arc::clone(&source.0));
        if let Some(source) = &source {
            source.control().check()?;
        }
        Ok(source)
    }
}
