//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-lock grants and acquisition lifecycle.

use super::cross_process::{
    relation_wait_claim, FileLockCoordinator, RelationClaimWait, RelationIdentityLease,
};
use super::{
    deadlock_detected, CrossAttachment, CrossWaitGuard, LockTable, RowLockManager, SQLError,
    WaitResolution, WAIT_SLICE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum RelationLockMode {
    AccessShare,
    RowShare,
    RowExclusive,
    ShareUpdateExclusive,
    Share,
    ShareRowExclusive,
    Exclusive,
    AccessExclusive,
}

impl RelationLockMode {
    pub(super) const ALL: [Self; 8] = [
        Self::AccessShare,
        Self::RowShare,
        Self::RowExclusive,
        Self::ShareUpdateExclusive,
        Self::Share,
        Self::ShareRowExclusive,
        Self::Exclusive,
        Self::AccessExclusive,
    ];

    /// The `PostgreSQL` table-lock conflict sets are not an ordering of strengths.
    pub fn conflicts_with(self, other: Self) -> bool {
        const CONFLICTS: [u8; 8] = [0x80, 0xc0, 0xf0, 0xf8, 0xec, 0xfc, 0xfe, 0xff];
        CONFLICTS[self as usize] & (1 << other as u8) != 0
    }
}

/// A temporary acquisition above a caller-owned mark. The session must not acquire unrelated locks until this guard is dropped.
pub struct ScopedRelationLock<'a> {
    manager: &'a RowLockManager,
    session_id: u64,
    table: u64,
    mode: RelationLockMode,
    keep_mark: u32,
    retained: bool,
}

impl ScopedRelationLock<'_> {
    /// Keep the successful binding acquisition in the caller's transaction/savepoint after catalog revalidation. No unrelated locks may be acquired while the temporary guard is alive.
    pub fn retain(self) {
        let mark = self.keep_mark;
        self.retain_at(mark);
    }

    /// Retain this mode at an enclosing transaction mark without extending any other mode already held on the relation.
    pub fn retain_at(mut self, mark: u32) {
        let mark = mark.min(self.keep_mark);
        let mut state = self.manager.state.lock();
        if let Some(grant) = state.relations.get_mut(&self.table).and_then(|grants| {
            grants
                .iter_mut()
                .find(|grant| grant.session_id == self.session_id)
        }) {
            for acquisition in &mut grant.acquisitions {
                if acquisition.mode == self.mode {
                    acquisition.mark = acquisition.mark.min(mark);
                }
            }
        }
        self.retained = true;
    }
}

impl Drop for ScopedRelationLock<'_> {
    fn drop(&mut self) {
        if !self.retained {
            self.manager
                .release_mark_above(self.session_id, self.keep_mark);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MarkedRelationMode {
    pub(super) mode: RelationLockMode,
    pub(super) mark: u32,
}

#[derive(Clone, Debug)]
pub(super) struct RelationLockGrant {
    pub(super) session_id: u64,
    pub(super) acquisitions: Vec<MarkedRelationMode>,
}

struct RelationRequest<'a> {
    session_id: u64,
    table: u64,
    mode: RelationLockMode,
    mark: u32,
    cancel: &'a uqa_core::CancellationToken,
}

impl RelationLockGrant {
    pub(super) fn conflicting_mode(&self, requested: RelationLockMode) -> Option<RelationLockMode> {
        self.acquisitions
            .iter()
            .map(|acquisition| acquisition.mode)
            .find(|mode| mode.conflicts_with(requested))
    }
}

impl RowLockManager {
    pub fn acquire_scoped_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        marks: (u32, u32),
        cancel: &uqa_core::CancellationToken,
    ) -> Result<ScopedRelationLock<'_>, SQLError> {
        let (keep_mark, mark) = marks;
        if mark <= keep_mark {
            return Err(SQLError::Internal(
                "temporary relation lock requires a newer mark".into(),
            ));
        }
        self.acquire_relation(session_id, table, mode, mark, cancel)?;
        Ok(ScopedRelationLock {
            manager: self,
            session_id,
            table,
            mode,
            keep_mark,
            retained: false,
        })
    }

    pub fn try_acquire_scoped_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        marks: (u32, u32),
        cancel: &uqa_core::CancellationToken,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        let (keep_mark, mark) = marks;
        if mark <= keep_mark {
            return Err(SQLError::Internal(
                "temporary relation lock requires a newer mark".into(),
            ));
        }
        Ok(self
            .try_acquire_relation(session_id, table, mode, mark, cancel)?
            .then(|| ScopedRelationLock {
                manager: self,
                session_id,
                table,
                mode,
                keep_mark,
                retained: false,
            }))
    }

    pub(super) fn release_relation_claims(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
    ) {
        if let Some(CrossAttachment::Active(coordinator)) = self.cross.as_ref() {
            let relation = self.relation_bytes(table);
            coordinator.release_relation(session_id, &relation, mode);
        }
    }

    pub fn acquire_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        mark: u32,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<(), SQLError> {
        self.acquire_relation_inner(
            RelationRequest {
                session_id,
                table,
                mode,
                mark,
                cancel,
            },
            true,
        )
        .map(|_| ())
    }

    /// Acquire a relation lock without waiting for conflicting holders. Short internal admission serialization is independent of the SQL wait policy; a failed attempt preserves this session's earlier modes and savepoint marks.
    pub fn try_acquire_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        mark: u32,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<bool, SQLError> {
        self.acquire_relation_inner(
            RelationRequest {
                session_id,
                table,
                mode,
                mark,
                cancel,
            },
            false,
        )
    }

    fn acquire_relation_inner(
        &self,
        request: RelationRequest<'_>,
        wait: bool,
    ) -> Result<bool, SQLError> {
        let coordinator = self.coordinator()?;
        let relation = self.relation_bytes(request.table);
        let mut identity = coordinator
            .map(|coordinator| coordinator.pin_relation(&relation, request.cancel))
            .transpose()?;
        self.wait_for_relation(request, wait, coordinator, identity.as_mut())
    }

    fn wait_for_relation(
        &self,
        request: RelationRequest<'_>,
        wait: bool,
        coordinator: Option<&FileLockCoordinator>,
        identity: Option<&mut RelationIdentityLease<'_>>,
    ) -> Result<bool, SQLError> {
        let RelationRequest {
            session_id,
            table,
            mode,
            mark,
            cancel,
        } = request;
        let slot = identity.as_deref().map(RelationIdentityLease::slot);
        let wanted = slot.map(|slot| relation_wait_claim(slot, mode));
        let cross_wait = CrossWaitGuard::new(self, coordinator, session_id);
        let mut wait_started = None;
        loop {
            let mut state = self.state.lock();
            let checked = wait_started
                .map_or_else(|| cancel.check(), |started| cancel.check_lock_wait(started));
            if let Err(error) = checked {
                state.waiting_relations.remove(table, session_id);
                drop(state);
                self.wake.notify_all();
                return Err(error.into());
            }
            let contended_claim =
                match try_grant_relation(&mut state, session_id, table, mode, mark) {
                    RelationGrantAttempt::Conflict => wanted,
                    RelationGrantAttempt::AlreadyHeld => {
                        state.waiting_relations.remove(table, session_id);
                        cross_wait.clear(&mut state)?;
                        return Ok(true);
                    }
                    RelationGrantAttempt::Granted => {
                        let foreign_conflict = if let Some(coordinator) = coordinator {
                            match coordinator.try_slot_claim(
                                session_id,
                                slot.expect("durable relation identity"),
                                mode,
                            ) {
                                Ok(Ok(())) => None,
                                Ok(Err(RelationClaimWait::Conflict(_))) => wanted,
                                Ok(Err(RelationClaimWait::AdmissionBusy)) => {
                                    rollback_relation_grant(&mut state, session_id, table);
                                    self.wake.wait_for(&mut state, WAIT_SLICE);
                                    continue;
                                }
                                Err(error) => {
                                    rollback_relation_grant(&mut state, session_id, table);
                                    state.waiting_relations.remove(table, session_id);
                                    drop(state);
                                    self.wake.notify_all();
                                    return Err(SQLError::Internal(error));
                                }
                            }
                        } else {
                            None
                        };
                        match foreign_conflict {
                            None => {
                                return self.finish_relation_grant(
                                    state,
                                    &request,
                                    identity,
                                    &cross_wait,
                                )
                            }
                            Some(contended) => {
                                rollback_relation_grant(&mut state, session_id, table);
                                Some(contended)
                            }
                        }
                    }
                };
            if !wait {
                state.waiting_relations.remove(table, session_id);
                drop(state);
                self.wake.notify_all();
                return Ok(false);
            }
            state.register_relation_wait(table, session_id, mode);
            match state.resolve_wait(session_id) {
                WaitResolution::Deadlock => {
                    state.waiting_relations.remove(table, session_id);
                    drop(state);
                    self.wake.notify_all();
                    return Err(deadlock_detected());
                }
                WaitResolution::Reordered => {
                    self.wake.notify_all();
                    continue;
                }
                WaitResolution::Waiting => {}
            }
            if let Err(error) = cross_wait.register(&mut state, contended_claim) {
                state.waiting_relations.remove(table, session_id);
                drop(state);
                self.wake.notify_all();
                return Err(error);
            }
            let started = *wait_started.get_or_insert_with(std::time::Instant::now);
            self.wake
                .wait_for(&mut state, cancel.lock_wait_slice(started, WAIT_SLICE));
        }
    }
    fn finish_relation_grant(
        &self,
        mut state: super::MutexGuard<'_, LockTable>,
        request: &RelationRequest<'_>,
        identity: Option<&mut RelationIdentityLease<'_>>,
        wait: &CrossWaitGuard<'_>,
    ) -> Result<bool, SQLError> {
        if let Some(identity) = identity {
            identity.retain();
        }
        state
            .waiting_relations
            .remove(request.table, request.session_id);
        if let Err(error) = wait.clear(&mut state) {
            rollback_relation_grant(&mut state, request.session_id, request.table);
            drop(state);
            self.release_relation_claims(request.session_id, request.table, request.mode);
            self.wake.notify_all();
            return Err(error);
        }
        Ok(true)
    }
}

/// Undo one just-granted relation acquisition whose cross-process claim failed: the newest acquisition of this session on the table.
fn rollback_relation_grant(state: &mut LockTable, session_id: u64, table: u64) {
    if let Some(grants) = state.relations.get_mut(&table) {
        grants.retain_mut(|grant| {
            if grant.session_id == session_id {
                grant.acquisitions.pop();
            }
            !grant.acquisitions.is_empty()
        });
        if grants.is_empty() {
            state.relations.remove(&table);
        }
    }
}

enum RelationGrantAttempt {
    Conflict,
    AlreadyHeld,
    Granted,
}

impl LockTable {
    pub(super) fn register_relation_wait(
        &mut self,
        table: u64,
        session: u64,
        mode: RelationLockMode,
    ) {
        let held = self
            .relations
            .get(&table)
            .and_then(|grants| grants.iter().find(|grant| grant.session_id == session));
        self.waiting_relations.register(table, session, mode, held);
    }
}

fn try_grant_relation(
    state: &mut LockTable,
    session_id: u64,
    table: u64,
    mode: RelationLockMode,
    mark: u32,
) -> RelationGrantAttempt {
    let grants = state.relations.entry(table).or_default();
    if grants
        .iter()
        .any(|grant| grant.session_id != session_id && grant.conflicting_mode(mode).is_some())
    {
        return RelationGrantAttempt::Conflict;
    }
    let existing = grants
        .iter_mut()
        .find(|grant| grant.session_id == session_id);
    if existing.as_deref().is_some_and(|grant| {
        grant
            .acquisitions
            .iter()
            .any(|acquisition| acquisition.mode == mode)
    }) {
        return RelationGrantAttempt::AlreadyHeld;
    }
    if state
        .waiting_relations
        .blockers(table, session_id, mode, existing.as_deref())
        .next()
        .is_some()
    {
        return RelationGrantAttempt::Conflict;
    }
    if let Some(existing) = existing {
        existing
            .acquisitions
            .push(MarkedRelationMode { mode, mark });
        return RelationGrantAttempt::Granted;
    }
    grants.push(RelationLockGrant {
        session_id,
        acquisitions: vec![MarkedRelationMode { mode, mark }],
    });
    RelationGrantAttempt::Granted
}

#[cfg(test)]
mod tests;
