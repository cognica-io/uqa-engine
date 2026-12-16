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
        prior: Option<&Version>,
        latest: Option<&Version>,
        control: &StorageReadControl,
    ) -> VersionResult<Option<BudgetedVec<u8>>> {
        let decode = |record: Option<&Version>| {
            record
                .and_then(|record| record.value())
                .map(|value| self.layout.decode(key, value, control))
                .transpose()
                .map(Option::unwrap_or_default)
        };
        let before = decode(prior)?;
        let after = self.layout.decode(key, value, control)?;
        let latest_state = decode(latest)?;
        (self.merge)(&before, &after, &latest_state)?
            .map(|state| self.layout.encode(key, value, &state, control))
            .transpose()
    }
}

/// The writer's preview includes its latest committed base. A fixed reader
/// sees only its own base plus the private delta. The writer and its commit
/// conditions must remain unchanged.
impl Delta<'_, i64> {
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
        let value = write
            .value()
            .ok_or(VersionError::InvalidEncoding("deleted counter preview"))?;
        let encoded = self
            .translate(key, value, prior.as_ref(), target.as_ref(), control)?
            .ok_or(VersionError::InvalidEncoding("missing counter preview"))?;
        Ok(Some(write.with_value(encoded)))
    }
}

pub(super) fn resolve<State: Default>(
    original: &PreparedRecordCommit,
    base: &dyn CommittedRecordSnapshot,
    current: &dyn CommittedRecordSnapshot,
    delta: &Delta<'_, State>,
    mode: ResolutionMode,
    control: &StorageReadControl,
) -> VersionResult<PreparedRecordCommit> {
    let kind = delta.kind;
    let mut writes = PreparedWritesBuilder::like(original, control)?;
    let mut originals = original.writes();
    while let Some(write) = originals.next(control)? {
        if write.kind() != kind {
            writes.push(write, control)?;
            continue;
        }
        let value = write.value().ok_or(VersionError::InvalidEncoding(
            "a record delta cannot stage a typed deletion",
        ))?;
        let prior = base.get(write.key(), control)?;
        let latest = current.get(write.key(), control)?;
        let deleted = latest
            .as_ref()
            .is_none_or(|record| record.value().is_none())
            && prior.as_ref().map(super::RecordVersion::sequence)
                != latest.as_ref().map(super::RecordVersion::sequence);
        let merged = if deleted {
            None
        } else {
            delta.translate(write.key(), value, prior.as_ref(), latest.as_ref(), control)?
        };
        let Some(merged) = merged else {
            // Preserve the original conditional replacement for object replacement or competing resets. The normal validator then reports a conflict rather than resurrecting an old relation's state.
            writes.push(write.clone().with_kind(RecordWriteKind::Canonical), control)?;
            continue;
        };
        writes.push(
            write
                .with_value(merged)
                .rebase(latest.as_ref().map(super::RecordVersion::sequence))
                .with_kind(mode.kind(kind)),
            control,
        )?;
    }
    Ok(writes
        .finish(control)?
        .resolved(original, current.sequence()))
}
