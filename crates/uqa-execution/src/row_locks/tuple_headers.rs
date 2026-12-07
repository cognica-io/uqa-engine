//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` tuple-header transitions for locking reads and physical updates.

use super::LockStrength;
use crate::storage_errors::storage_error;
use uqa_core::{memory::BudgetedVec, TupleLocation};
use uqa_sql::SQLError;
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        MultiXactMember, MultiXactMembers, MultiXactStatus, MultiXactStore, TupleMarkChange,
        TupleVersionMark, TupleVersionMarks, TupleXmax,
    },
    read_control::StorageReadControl,
};

pub const fn locker_status(strength: LockStrength) -> MultiXactStatus {
    match strength {
        LockStrength::ForKeyShare => MultiXactStatus::ForKeyShare,
        LockStrength::ForShare => MultiXactStatus::ForShare,
        LockStrength::ForNoKeyUpdate => MultiXactStatus::ForNoKeyUpdate,
        LockStrength::ForUpdate => MultiXactStatus::ForUpdate,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemberState {
    Current,
    Running,
    CommittedUpdate,
    Finished,
}

impl MemberState {
    fn live(self) -> bool {
        matches!(self, Self::Current | Self::Running)
    }
}

pub struct TupleHeaderTarget<'a> {
    pub marks: &'a dyn TupleVersionMarks,
    pub groups: &'a dyn MultiXactStore,
    pub table: DocumentIdNamespace,
    pub location: TupleLocation,
}

pub struct TupleTransition {
    pub mark: TupleVersionMark,
    pub inherited: Option<TupleXmax>,
}

#[derive(Clone, Copy)]
pub enum TupleHeaderOperation<'a> {
    Lock,
    Retire {
        command: u32,
        retirements: Option<&'a uqa_storage::mvcc::TupleRetirementCommand>,
    },
}

impl TupleHeaderTarget<'_> {
    pub fn apply(
        &self,
        initial: Option<TupleXmax>,
        incoming: MultiXactMember,
        operation: TupleHeaderOperation<'_>,
        control: &StorageReadControl,
        mut state: impl FnMut(MultiXactMember) -> Result<MemberState, SQLError>,
    ) -> Result<TupleTransition, SQLError> {
        loop {
            let previous = self
                .marks
                .read_mark(self.table, self.location, control)
                .map_err(|error| storage_error("read tuple header", &error))?;
            let (xmax, inherited) = self.merge(
                previous.map(|mark| mark.xmax).or(initial),
                incoming,
                control,
                &mut state,
            )?;
            let change = match operation {
                TupleHeaderOperation::Retire { command, .. } => {
                    TupleMarkChange::Retire { xmax, command }
                }
                TupleHeaderOperation::Lock => TupleMarkChange::Lock(xmax),
            };
            let mark = change.apply(previous);
            let matched = match operation {
                TupleHeaderOperation::Retire {
                    retirements: Some(group),
                    ..
                } => self.marks.prepare_retirement(
                    group,
                    self.table,
                    self.location,
                    previous,
                    mark,
                    control,
                ),
                _ => self.marks.compare_exchange_mark(
                    self.table,
                    self.location,
                    previous,
                    mark,
                    control,
                ),
            }
            .map_err(|error| storage_error("publish tuple header", &error))?;
            if matched {
                return Ok(TupleTransition { mark, inherited });
            }
        }
    }

    fn merge(
        &self,
        previous: Option<TupleXmax>,
        incoming: MultiXactMember,
        control: &StorageReadControl,
        state: &mut impl FnMut(MultiXactMember) -> Result<MemberState, SQLError>,
    ) -> Result<(TupleXmax, Option<TupleXmax>), SQLError> {
        let single = TupleXmax::Transaction(incoming);
        let Some(previous) = previous else {
            return Ok((single, None));
        };
        let group;
        let members = match &previous {
            TupleXmax::Transaction(member) => std::slice::from_ref(member),
            TupleXmax::MultiXact(id) => {
                group = self
                    .groups
                    .multi_xact_members(*id, control)
                    .map_err(|error| storage_error("read tuple MultiXact", &error))?
                    .ok_or_else(|| {
                        SQLError::Internal(format!("tuple MultiXact {id} has no members"))
                    })?;
                group.members()
            }
        };
        let mut retained = BudgetedVec::new(control.memory());
        let mut inherited = None;
        let mut already_a_member = false;
        for &member in members {
            control.production_control().check()?;
            let state = state(member)?;
            if state.live() && !member.status.is_update() && incoming.status.is_update() {
                inherited = Some(match previous {
                    TupleXmax::Transaction(member) => {
                        TupleXmax::single(member.xid, MultiXactStatus::ForKeyShare)
                    }
                    multi @ TupleXmax::MultiXact(_) => multi,
                });
            }
            if state == MemberState::Current
                && !incoming.status.is_update()
                && member.status.lock_mode() >= incoming.status
            {
                return Ok((previous, None));
            }
            if state.live() || state == MemberState::CommittedUpdate {
                if matches!(previous, TupleXmax::Transaction(_)) && member.xid == incoming.xid {
                    let lock = incoming.status.lock_mode().max(member.status.lock_mode());
                    let status = if incoming.status.is_update() {
                        if lock == MultiXactStatus::ForUpdate {
                            MultiXactStatus::Update
                        } else {
                            MultiXactStatus::NoKeyUpdate
                        }
                    } else {
                        lock
                    };
                    return Ok((TupleXmax::single(incoming.xid, status), inherited));
                }
                already_a_member |= member == incoming;
                retained.push(member)?;
            }
        }
        if already_a_member {
            return Ok((previous, inherited));
        }
        if retained.is_empty() {
            return Ok((single, inherited));
        }
        retained.push(incoming)?;
        let members = MultiXactMembers::new(retained, control)
            .map_err(|error| storage_error("form tuple MultiXact", &error.into_storage_error()))?;
        let id = self
            .groups
            .create_multi_xact(&members, control)
            .map_err(|error| storage_error("allocate tuple MultiXact", &error))?;
        Ok((TupleXmax::MultiXact(id), inherited))
    }
}
