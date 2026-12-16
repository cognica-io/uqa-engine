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

pub(super) fn resolve<State: Default>(
    original: &PreparedRecordCommit,
    base: &dyn CommittedRecordSnapshot,
    current: &dyn CommittedRecordSnapshot,
    delta: &Delta<'_, State>,
    mode: ResolutionMode,
    control: &StorageReadControl,
) -> VersionResult<PreparedRecordCommit> {
    let Delta {
        kind,
        layout,
        merge,
    } = *delta;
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
        let decode = |record: Option<&super::RecordVersion<super::SharedRecordValue>>| {
            record
                .and_then(|record| record.value())
                .map(|value| layout.decode(write.key(), value, control))
                .transpose()
                .map(Option::unwrap_or_default)
        };
        let before = decode(prior.as_ref())?;
        let after = layout.decode(write.key(), value, control)?;
        let latest_state = decode(latest.as_ref())?;
        let deleted = latest
            .as_ref()
            .is_none_or(|record| record.value().is_none())
            && prior.as_ref().map(super::RecordVersion::sequence)
                != latest.as_ref().map(super::RecordVersion::sequence);
        let merged = if deleted {
            None
        } else {
            merge(&before, &after, &latest_state)?
        };
        let Some(merged) = merged else {
            // Preserve the original conditional replacement for object replacement or competing resets. The normal validator then reports a conflict rather than resurrecting an old relation's state.
            writes.push(write.clone().with_kind(RecordWriteKind::Canonical), control)?;
            continue;
        };
        let encoded = layout.encode(write.key(), value, &merged, control)?;
        writes.push(
            write
                .with_value(encoded)
                .rebase(latest.as_ref().map(super::RecordVersion::sequence))
                .with_kind(mode.kind(kind)),
            control,
        )?;
    }
    Ok(writes
        .finish(control)?
        .resolved(original, current.sequence()))
}
