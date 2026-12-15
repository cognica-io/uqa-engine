//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A subscription tracks each local table by its catalog identity. The
//! publisher's names are resolved only when the publication list is read.

use super::StoredSubscription;
use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{memory::ProductionControl, LogSequenceNumber};

/// Durable states in the `pg_subscription_rel` catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubscriptionRelationState {
    Initialize,
    Copying,
    FinishedCopy,
    Synchronized,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionRelation {
    pub relation: NonZeroU32,
    pub(crate) state: SubscriptionRelationState,
    pub(crate) lsn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableSyncProgress {
    BeginCopy,
    FinishCopy,
    Synchronized(LogSequenceNumber),
    AppliedThrough(LogSequenceNumber),
}

impl SubscriptionRelation {
    pub const fn new(relation: NonZeroU32, copy_data: bool) -> Self {
        Self {
            relation,
            state: if copy_data {
                SubscriptionRelationState::Initialize
            } else {
                SubscriptionRelationState::Ready
            },
            lsn: 0,
        }
    }

    pub const fn state(&self) -> SubscriptionRelationState {
        self.state
    }

    pub const fn position(&self) -> Option<LogSequenceNumber> {
        if self.lsn == 0 {
            None
        } else {
            Some(LogSequenceNumber(self.lsn))
        }
    }

    fn valid(self) -> bool {
        use SubscriptionRelationState as State;
        match self.state {
            State::Initialize | State::Copying | State::FinishedCopy => self.lsn == 0,
            State::Synchronized => self.lsn != 0,
            State::Ready => true,
        }
    }

    /// A restarted table copy can resume from the copying state. The main
    /// apply worker takes over only after reaching the synchronization point.
    pub fn advance(&mut self, progress: TableSyncProgress) -> Result<bool, SQLError> {
        use SubscriptionRelationState as State;
        use TableSyncProgress as Progress;
        let (state, position) = match (self.state, progress) {
            (State::Initialize, Progress::BeginCopy) => (State::Copying, 0),
            (State::Copying, Progress::BeginCopy) => return Ok(false),
            (State::Copying, Progress::FinishCopy) => (State::FinishedCopy, 0),
            (State::FinishedCopy, Progress::Synchronized(pos)) if pos.0 != 0 => {
                (State::Synchronized, pos.0)
            }
            (State::Synchronized, Progress::AppliedThrough(pos)) => {
                if pos.0 < self.lsn {
                    return Ok(false);
                }
                (State::Ready, pos.0)
            }
            _ => {
                return Err(SQLError::Routine {
                    sqlstate: "55000".into(),
                    message: "invalid subscription table synchronization transition".into(),
                })
            }
        };
        self.state = state;
        self.lsn = position;
        Ok(true)
    }
}

impl StoredSubscription {
    pub fn relation_index(&self, oid: NonZeroU32) -> Option<usize> {
        self.relations
            .binary_search_by_key(&oid, |row| row.relation)
            .ok()
    }

    /// The relation ID orders the stored image and uniquely identifies
    /// each mapping within the subscription, even for overlapping publications.
    pub(super) fn validate_relations(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut previous = None;
        for row in &self.relations {
            control.check()?;
            if !row.valid() || previous.is_some_and(|id| id >= row.relation) {
                return Err(crate::ast::stored_input::invalid().into());
            }
            previous = Some(row.relation);
        }
        Ok(())
    }
}
