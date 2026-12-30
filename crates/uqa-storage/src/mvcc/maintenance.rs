//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rebase typed record changes without recomputing statistics or replaying model callbacks.

use uqa_core::memory::BudgetedVec;

use super::{
    commit::{PreparedWritesBuilder, RecordWriteKind},
    resolution::ResolutionMode,
    CommittedRecordSnapshot, PreparedRecordCommit, VersionError, VersionResult,
};
use crate::{read_control::StorageReadControl, statistics_maintenance::StatisticsMaintenance};

/// A provider decodes the same state from the original snapshot, private
/// replacement and current committed record. Only Storage selects the merge law.
pub trait RecordDeltaLayout<State = StatisticsMaintenance>: Send + Sync {
    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<State>;
    fn encode(
        &self,
        key: &[u8],
        template: &[u8],
        state: &State,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>>;
}

pub(super) struct Delta<'a, State> {
    kind: RecordWriteKind,
    layout: &'a dyn RecordDeltaLayout<State>,
    merge: fn(&State, &State, &State) -> VersionResult<Option<State>>,
}

impl<'a> Delta<'a, StatisticsMaintenance> {
    pub(super) fn statistics(layout: &'a dyn RecordDeltaLayout<StatisticsMaintenance>) -> Self {
        Self {
            kind: RecordWriteKind::StatisticsMaintenance,
            layout,
            merge: StatisticsMaintenance::merge,
        }
    }
}

impl<'a> Delta<'a, crate::vector_index::SharedUnitSum> {
    pub(super) fn vector_sum(
        layout: &'a dyn RecordDeltaLayout<crate::vector_index::SharedUnitSum>,
    ) -> Self {
        Self {
            kind: RecordWriteKind::VectorSum,
            layout,
            merge: crate::vector_index::SharedUnitSum::merge,
        }
    }
}

impl<'a> Delta<'a, i64> {
    pub(super) fn counter(layout: &'a dyn RecordDeltaLayout<i64>) -> Self {
        Self {
            kind: RecordWriteKind::ModelCounter,
            layout,
            merge: |before, after, latest| {
                // A difference between two valid i64 previews can require 65 bits.
                let result = i128::from(*latest) + i128::from(*after) - i128::from(*before);
                i64::try_from(result)
                    .map(Some)
                    .map_err(|_| VersionError::CounterOverflow)
            },
        }
    }
}

type Version = super::RecordVersion<super::SharedRecordValue>;

impl<State: Default> Delta<'_, State> {
    fn translate(
        &self,
        key: &[u8],
        value: &[u8],
        prior: Option<Version>,
        latest: Option<Version>,
        control: &StorageReadControl,
    ) -> VersionResult<Option<BudgetedVec<u8>>> {
        // Release each provider buffer as soon as it has been decoded.
        // The unchanged base needs only one state for the typed merge.
        let decode = |record: Option<Version>| {
            record
                .as_ref()
                .and_then(|record| record.value())
                .map(|value| self.layout.decode(key, value, control))
                .transpose()
                .map(Option::unwrap_or_default)
        };
        let merged = {
            let same =
                prior.as_ref().map(Version::sequence) == latest.as_ref().map(Version::sequence);
            let current = if same {
                drop(latest);
                None
            } else {
                Some(decode(latest)?)
            };
            let before = decode(prior)?;
            let after = self.layout.decode(key, value, control)?;
            (self.merge)(&before, &after, current.as_ref().unwrap_or(&before))?
        };
        merged
            .map(|state| self.layout.encode(key, value, &state, control))
            .transpose()
    }
}

/// The writer's preview includes its latest committed base. A fixed reader
/// sees only its own base plus the private delta. The writer and its commit
/// conditions must remain unchanged.
impl<State: Default> Delta<'_, State> {
    pub(super) fn project(
        &self,
        write: super::PreparedRecordWrite,
        base: &dyn CommittedRecordSnapshot,
        selected: &dyn CommittedRecordSnapshot,
        control: &StorageReadControl,
    ) -> VersionResult<Option<super::PreparedRecordWrite>> {
        if write.kind() != self.kind {
            return Ok(None);
        }
        let key = write.key();
        let prior = base.get(key, control)?;
        let target = selected.get(key, control)?;
        if prior.as_ref().map(super::RecordVersion::sequence)
            == target.as_ref().map(super::RecordVersion::sequence)
        {
            return Ok(None);
        }
        let value = write.value().ok_or(VersionError::InvalidEncoding(
            "deleted private delta preview",
        ))?;
        let encoded = self.translate(key, value, prior, target, control)?.ok_or(
            VersionError::InvalidEncoding("missing private delta preview"),
        )?;
        Ok(Some(write.with_value(encoded)))
    }
}

impl<State: Default> Delta<'_, State> {
    fn rebase(
        &self,
        write: super::PreparedRecordWrite,
        base: &dyn CommittedRecordSnapshot,
        current: &dyn CommittedRecordSnapshot,
        mode: ResolutionMode,
        control: &StorageReadControl,
    ) -> VersionResult<super::PreparedRecordWrite> {
        let value = write.value().ok_or(VersionError::InvalidEncoding(
            "a record delta cannot stage a typed deletion",
        ))?;
        let prior = base.get(write.key(), control)?;
        let latest = current.get(write.key(), control)?;
        let revision = latest.as_ref().map(Version::sequence);
        let deleted = latest
            .as_ref()
            .is_none_or(|record| record.value().is_none())
            && prior.as_ref().map(super::RecordVersion::sequence) != revision;
        let merged = if deleted {
            None
        } else {
            self.translate(write.key(), value, prior, latest, control)?
        };
        let Some(merged) = merged else {
            // Preserve the original conditional replacement for object replacement or competing resets. The normal validator then reports a conflict rather than resurrecting an old relation's state.
            return Ok(write.with_kind(RecordWriteKind::Canonical));
        };
        Ok(write
            .with_value(merged)
            .rebase(revision)
            .with_kind(mode.kind(self.kind)))
    }
}

pub(super) fn has_deltas(prepared: &PreparedRecordCommit) -> bool {
    [
        RecordWriteKind::StatisticsMaintenance,
        RecordWriteKind::ModelCounter,
        RecordWriteKind::VectorSum,
    ]
    .into_iter()
    .any(|kind| prepared.has_kind(kind))
}

/// Translate all additive record kinds in one pass over the prepared writes.
pub(super) fn resolve(
    original: &PreparedRecordCommit,
    base: &dyn CommittedRecordSnapshot,
    current: &dyn CommittedRecordSnapshot,
    persistence: &dyn super::VersionedPersistence,
    mode: ResolutionMode,
    control: &StorageReadControl,
) -> VersionResult<PreparedRecordCommit> {
    let statistics = Delta::statistics(persistence.maintenance_record_layout());
    let counter = Delta::counter(persistence.model_counter_layout());
    let sum = Delta::vector_sum(persistence.vector_sum_layout());
    let mut writes = PreparedWritesBuilder::like(original, control)?;
    let mut originals = original.writes();
    while let Some(write) = originals.next(control)? {
        let translated = match write.kind() {
            RecordWriteKind::StatisticsMaintenance => {
                statistics.rebase(write, base, current, mode, control)?
            }
            RecordWriteKind::ModelCounter => counter.rebase(write, base, current, mode, control)?,
            RecordWriteKind::VectorSum => sum.rebase(write, base, current, mode, control)?,
            _ => write,
        };
        writes.push(translated, control)?;
    }
    Ok(writes
        .finish(control)?
        .resolved(original, current.sequence()))
}
