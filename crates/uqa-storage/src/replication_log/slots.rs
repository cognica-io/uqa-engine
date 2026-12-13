//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Replication slots pin a byte position in the same publication log as
//! origin progress. Permanent entries are part of the sealed checkpoint.
//! Temporary entries use the backend registry and never enter that checkpoint.

use super::{invalid, ReplicationImage, ReplicationLog};
use crate::StorageBackendResult;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{
    replication_slot::{SlotName, DEFAULT_MAX_REPLICATION_SLOTS},
    LogSequenceNumber,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputPlugin {
    PGOutput,
    TestDecoding,
}

impl OutputPlugin {
    pub const fn name(self) -> &'static str {
        match self {
            Self::PGOutput => "pgoutput",
            Self::TestDecoding => "test_decoding",
        }
    }

    pub fn resolve(name: &str) -> Option<Self> {
        [Self::PGOutput, Self::TestDecoding]
            .into_iter()
            .find(|plugin| plugin.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logical {
    pub plugin: OutputPlugin,
    pub catalog_xmin: NonZeroU32,
    pub confirmed: LogSequenceNumber,
    pub two_phase_at: Option<LogSequenceNumber>,
    pub failover: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub name: SlotName,
    pub creation: LogSequenceNumber,
    pub restart: Option<LogSequenceNumber>,
    pub logical: Option<Logical>,
    pub inactive_since: i64,
}

impl Slot {
    pub fn progress(self) -> Option<LogSequenceNumber> {
        self.logical
            .map(|logical| logical.confirmed)
            .or(self.restart)
    }

    pub fn advance(&mut self, position: LogSequenceNumber) -> StorageBackendResult<()> {
        let old = self
            .progress()
            .ok_or_else(|| invalid("slot has not reserved the log"))?;
        if position < old {
            return Err(invalid("slot position cannot move backwards"));
        }
        if let Some(logical) = &mut self.logical {
            logical.confirmed = position;
        } else {
            self.restart = Some(position);
        }
        Ok(())
    }

    fn valid(&self, end: LogSequenceNumber) -> bool {
        if self.creation.0 == 0
            || self.creation > end
            || self.restart.is_some_and(|lsn| lsn.0 == 0 || lsn > end)
        {
            return false;
        }
        self.logical.is_none_or(|logical| {
            self.restart
                .is_some_and(|restart| restart <= logical.confirmed)
                && logical.confirmed <= end
                && logical
                    .two_phase_at
                    .is_none_or(|at| at.0 != 0 && at <= logical.confirmed)
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Source {
    Physical {
        reserve: bool,
    },
    Logical {
        plugin: OutputPlugin,
        catalog_xmin: NonZeroU32,
        two_phase: bool,
        failover: bool,
    },
    Copy {
        restart: LogSequenceNumber,
        logical: Option<Logical>,
    },
}

impl Source {
    pub fn create(self, name: SlotName, position: LogSequenceNumber, now: i64) -> Slot {
        let (restart, logical) = match self {
            Self::Physical { reserve } => (reserve.then_some(position), None),
            Self::Logical {
                plugin,
                catalog_xmin,
                two_phase,
                failover,
            } => (
                Some(position),
                Some(Logical {
                    plugin,
                    catalog_xmin,
                    confirmed: position,
                    two_phase_at: two_phase.then_some(position),
                    failover,
                }),
            ),
            Self::Copy { restart, logical } => (
                Some(restart),
                logical.map(|data| Logical {
                    two_phase_at: None,
                    failover: false,
                    ..data
                }),
            ),
        };
        Slot {
            name,
            creation: position,
            restart,
            logical,
            inactive_since: now,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum SlotChange {
    /// Establish the position of a temporary slot without persisting any
    /// of its backend-owned data.
    Reserve,
    Create {
        name: SlotName,
        source: Source,
        now: i64,
    },
    Advance {
        name: SlotName,
        position: LogSequenceNumber,
        now: i64,
    },
    Drop(SlotName),
}

/// Fixed-capacity cells preserve scan order across drops, recovery and reuse.
#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pool([Option<Slot>; DEFAULT_MAX_REPLICATION_SLOTS]);

impl Pool {
    pub(super) fn validate(&self, end: LogSequenceNumber) -> StorageBackendResult<()> {
        for (i, slot) in self.0.iter().enumerate() {
            if let Some(slot) = slot {
                if !slot.valid(end)
                    || self.0[..i]
                        .iter()
                        .flatten()
                        .any(|s| s.name == slot.name || s.creation == slot.creation)
                {
                    return Err(invalid("inconsistent replication slot checkpoint"));
                }
            }
        }
        Ok(())
    }
}

impl ReplicationLog {
    pub const fn position_at_end(&self) -> LogSequenceNumber {
        LogSequenceNumber(self.end)
    }

    pub fn output_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.output
            .iter()
            .flat_map(|pool| pool.0.iter().flatten())
            .copied()
    }

    pub fn change_slot(
        self,
        change: SlotChange,
        capacity: usize,
    ) -> StorageBackendResult<ReplicationImage> {
        self.append_entry(&change, capacity)
    }

    pub(super) fn replay_slot(
        &mut self,
        change: SlotChange,
        previous_end: LogSequenceNumber,
    ) -> StorageBackendResult<()> {
        let end = self.position_at_end();
        match change {
            SlotChange::Reserve => return Ok(()),
            SlotChange::Create { name, source, now } => {
                if let Source::Copy { restart, logical } = source {
                    if restart > previous_end
                        || logical.is_some_and(|data| data.confirmed > previous_end)
                    {
                        return Err(invalid("copy points past the replication log"));
                    }
                }
                let pool = self.output.get_or_insert_with(Box::default);
                let free = pool
                    .0
                    .iter_mut()
                    .find(|slot| slot.is_none())
                    .ok_or_else(|| invalid("replication slot limit exceeded"))?;
                *free = Some(source.create(name, end, now));
            }
            SlotChange::Drop(name) | SlotChange::Advance { name, .. } => {
                let cell = self
                    .output
                    .iter_mut()
                    .flat_map(|pool| pool.0.iter_mut())
                    .find(|slot| slot.is_some_and(|s| s.name == name))
                    .ok_or_else(|| invalid("unknown replication slot"))?;
                if let SlotChange::Advance { position, now, .. } = change {
                    if position > previous_end {
                        return Err(invalid("slot advance past end of log"));
                    }
                    let slot = cell.as_mut().expect("occupied cell");
                    slot.advance(position)?;
                    slot.inactive_since = now;
                } else {
                    *cell = None;
                }
            }
        }
        let pool = self.output.as_ref().expect("slot operation has a pool");
        pool.validate(end)?;
        if pool.0.iter().all(Option::is_none) {
            self.output = None;
        }
        Ok(())
    }
}
