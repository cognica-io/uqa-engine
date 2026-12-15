//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-lock grants and acquisition lifecycle.

use super::cross_process::{
    relation_wait_claim, FileLockCoordinator, RelationClaimWait, RelationIdentityLease,
};
use super::{CrossAttachment, CrossWaitGuard, LockTable, RowLockManager, SQLError, WAIT_SLICE};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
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
    fn strong_tag(
        self,
        path: super::fastpath::RelationPath,
    ) -> Option<super::fastpath::FastPathTag> {
        path.local().filter(|_| self > Self::ShareUpdateExclusive)
    }

    pub(super) fn strong_partition(self, path: super::fastpath::RelationPath) -> Option<u16> {
        self.strong_tag(path).map(|tag| tag.partition)
    }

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

    pub const fn sql_name(self) -> &'static str {
        match self {
            Self::AccessShare => "AccessShareLock",
            Self::RowShare => "RowShareLock",
            Self::RowExclusive => "RowExclusiveLock",
            Self::ShareUpdateExclusive => "ShareUpdateExclusiveLock",
            Self::Share => "ShareLock",
            Self::ShareRowExclusive => "ShareRowExclusiveLock",
            Self::Exclusive => "ExclusiveLock",
            Self::AccessExclusive => "AccessExclusiveLock",
        }
    }

    pub const fn for_tuple(strength: super::LockStrength) -> Self {
        match strength {
            super::LockStrength::ForKeyShare => Self::AccessShare,
            super::LockStrength::ForShare => Self::RowShare,
            super::LockStrength::ForNoKeyUpdate => Self::Exclusive,
            super::LockStrength::ForUpdate => Self::AccessExclusive,
        }
    }

    /// The `PostgreSQL` table-lock conflict sets are not an ordering of strengths.
    pub fn conflicts_with(self, other: Self) -> bool {
        const CONFLICTS: [u8; 8] = [0x80, 0xc0, 0xf0, 0xf8, 0xec, 0xfc, 0xfe, 0xff];
        CONFLICTS[self as usize] & (1 << other as u8) != 0
    }
}

/// A temporary relation acquisition. Dropping the guard releases its own new grant.
pub struct ScopedRelationLock<'a> {
    manager: &'a RowLockManager,
    session_id: u64,
    table: u64,
    mode: RelationLockMode,
    acquisition_id: u64,
    keep_mark: u32,
    retained: bool,
    newly_acquired: bool,
}

impl ScopedRelationLock<'_> {
    /// Whether this acquisition added a lock mode to the session at the current mark.
    pub const fn newly_acquired(&self) -> bool {
        self.newly_acquired
    }

    /// Keep the successful binding acquisition in the caller's transaction/savepoint after catalog revalidation.
    pub fn retain(self) {
        let mark = self.keep_mark;
        self.retain_at(mark);
    }

    /// Retain this mode at an enclosing transaction mark without extending any other mode already held on the relation.
    pub fn retain_at(mut self, mark: u32) {
        let mark = mark.min(self.keep_mark);
        self.transfer(|previous| previous.map(|current| current.min(mark)));
        self.retained = true;
    }

    /// Hand a grant from the current transaction to this command guard. A nested acquisition borrows an enclosing command's grant. The first guard releases it on every exit.
    #[must_use]
    pub fn across_transactions(mut self) -> Self {
        self.newly_acquired = self.transfer(|_| None);
        self
    }

    fn transfer(&self, update: impl FnOnce(Option<u32>) -> Option<u32>) -> bool {
        let mut state = self.manager.state.lock();
        let Some(acquisition) = state
            .relations
            .get_mut(&self.table)
            .and_then(|grants| {
                grants
                    .iter_mut()
                    .find(|grant| grant.session_id == self.session_id)
            })
            .and_then(|grant| {
                grant.acquisitions.iter_mut().find(|held| {
                    held.acquisition_id == self.acquisition_id && held.mode == self.mode
                })
            })
        else {
            return false;
        };
        let previous = acquisition.transaction_mark;
        acquisition.transaction_mark = update(previous);
        previous != acquisition.transaction_mark
    }
}

impl Drop for ScopedRelationLock<'_> {
    fn drop(&mut self) {
        if self.newly_acquired && !self.retained {
            let released = take_relation_grant(
                &mut self.manager.state.lock(),
                self.session_id,
                self.table,
                self.acquisition_id,
            );
            if let Some(mode) = released {
                self.manager
                    .release_relation_claims(self.session_id, self.table, mode);
                self.manager.wake.notify_all();
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MarkedRelationMode {
    pub(super) acquisition_id: u64,
    pub(super) mode: RelationLockMode,
    /// A command guard or a detached owner releases its own unmarked mode.
    pub(super) transaction_mark: Option<u32>,
    pub(super) fastpath: bool,
    pub(super) strong_partition: Option<u16>,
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
    tuple_mark: bool,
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
    /// The scoped grant drops before its transient identity, preserving the native name through release.
    pub(super) fn acquire_tuple_queue(
        &self,
        request: &super::LockRequest<'_>,
        tag: super::TupleWaitTarget,
    ) -> Result<
        (
            ScopedRelationLock<'_>,
            super::Arc<super::identity_registry::Retained>,
        ),
        SQLError,
    > {
        let identity = self
            .identities
            .temporary(super::LockRelationIdentity::Tuple(tag));
        let grant = self
            .scoped_mode(
                RelationRequest {
                    session_id: request.session_id,
                    table: identity.table,
                    mode: RelationLockMode::for_tuple(request.strength),
                    mark: request.mark,
                    cancel: request.cancel,
                    tuple_mark: false,
                },
                None,
                true,
            )?
            .expect("blocking acquisition");
        Ok((grant, identity))
    }

    pub(super) fn origin_publication_lock(
        &self,
        session_id: u64,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<ScopedRelationLock<'_>, SQLError> {
        self.scoped_mode(
            RelationRequest {
                session_id,
                table: self.origin_publication_key(),
                mode: RelationLockMode::AccessExclusive,
                mark: 0,
                cancel,
                tuple_mark: false,
            },
            None,
            true,
        )
        .map(|guard| guard.expect("blocking acquisition").across_transactions())
    }

    pub fn acquire_scoped_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        marks: (u32, u32),
        cancel: &uqa_core::CancellationToken,
    ) -> Result<ScopedRelationLock<'_>, SQLError> {
        Ok(self
            .scoped_mode(
                RelationRequest {
                    session_id,
                    table,
                    mode,
                    mark: marks.1,
                    cancel,
                    tuple_mark: false,
                },
                Some(marks.0),
                true,
            )?
            .expect("blocking acquisition"))
    }

    pub fn try_acquire_scoped_relation(
        &self,
        session_id: u64,
        table: u64,
        mode: RelationLockMode,
        marks: (u32, u32),
        cancel: &uqa_core::CancellationToken,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        self.scoped_mode(
            RelationRequest {
                session_id,
                table,
                mode,
                mark: marks.1,
                cancel,
                tuple_mark: false,
            },
            Some(marks.0),
            false,
        )
    }

    /// A catalog tuple already held at the requested or a stronger row mode reuses that grant.
    pub fn acquire_catalog_tuple_mark(
        &self,
        session_id: u64,
        key: &super::shared_objects::CatalogTupleKey,
        strength: super::LockStrength,
        marks: (u32, u32),
        wait: uqa_sql::ast::LockWait,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        self.scoped_mode(
            RelationRequest {
                session_id,
                table: self.shared_catalog_key(key.lock()),
                mode: RelationLockMode::for_tuple(strength),
                mark: marks.1,
                cancel,
                tuple_mark: true,
            },
            Some(marks.0),
            wait == uqa_sql::ast::LockWait::Block,
        )
    }

    fn scoped_mode(
        &self,
        request: RelationRequest<'_>,
        promotion_mark: Option<u32>,
        wait: bool,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        if promotion_mark.is_some_and(|keep| request.mark <= keep) {
            return Err(SQLError::Internal(
                "temporary relation lock requires a newer mark".into(),
            ));
        }
        let keep_mark = promotion_mark.unwrap_or(request.mark);
        let RelationRequest {
            session_id,
            table,
            mode,
            ..
        } = request;
        let (acquisition_id, newly_acquired) = match self.acquire_relation_inner(request, wait)? {
            RelationGrantAttempt::AlreadyHeld(id) => (id, false),
            RelationGrantAttempt::Granted(id) => (id, true),
            RelationGrantAttempt::Conflict => return Ok(None),
        };
        Ok(Some(ScopedRelationLock {
            manager: self,
            session_id,
            table,
            mode,
            acquisition_id,
            keep_mark,
            newly_acquired,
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
                tuple_mark: false,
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
                tuple_mark: false,
            },
            false,
        )
        .map(|outcome| outcome != RelationGrantAttempt::Conflict)
    }

    fn acquire_relation_inner(
        &self,
        request: RelationRequest<'_>,
        wait: bool,
    ) -> Result<RelationGrantAttempt, SQLError> {
        let coordinator = self.coordinator()?;
        let relation = self.relation_bytes(request.table);
        let path = super::fastpath::RelationPath::of(&relation);
        let mut identity = coordinator
            .map(|coordinator| coordinator.pin_relation(&relation, request.cancel))
            .transpose()?;
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        let _strong = identity
            .as_ref()
            .filter(|_| request.mode > RelationLockMode::ShareUpdateExclusive)
            .map(|lease| lease.begin_strong_request(request.session_id, path.local()))
            .transpose()?;
        let local_path = if coordinator.is_none() {
            path
        } else {
            super::fastpath::RelationPath::SharedTable
        };
        let _local_strong = request
            .mode
            .strong_tag(local_path)
            .map(|tag| super::fastpath::StrongRequest::new(self, tag));
        self.wait_for_relation(request, wait, coordinator, identity.as_mut(), local_path)
    }

    fn wait_for_relation(
        &self,
        request: RelationRequest<'_>,
        wait: bool,
        coordinator: Option<&FileLockCoordinator>,
        identity: Option<&mut RelationIdentityLease<'_>>,
        local_path: super::fastpath::RelationPath,
    ) -> Result<RelationGrantAttempt, SQLError> {
        let RelationRequest {
            session_id,
            table,
            mode,
            cancel,
            ..
        } = request;
        let slot = identity.as_deref().map(RelationIdentityLease::slot);
        let wanted = slot.map(|slot| relation_wait_claim(slot, mode));
        let cross_wait = CrossWaitGuard::new(coordinator, session_id);
        let mut wait_started = None;
        loop {
            let admission = self.prepared_admission()?;
            let mut state = self.state.lock();
            let checked = wait_started
                .map_or_else(|| cancel.check(), |started| cancel.check_lock_wait(started));
            if let Err(error) = checked {
                state.waiting_relations.remove(table, session_id);
                drop(state);
                self.wake.notify_all();
                return Err(error.into());
            }
            let contended_claim = match self.try_grant_relation(&mut state, &request, local_path) {
                RelationGrantAttempt::Conflict => wanted,
                RelationGrantAttempt::AlreadyHeld(id) => {
                    state.waiting_relations.remove(table, session_id);
                    cross_wait.clear()?;
                    return Ok(RelationGrantAttempt::AlreadyHeld(id));
                }
                RelationGrantAttempt::Granted(id) => {
                    let foreign_conflict = if let Some(coordinator) = coordinator {
                        match coordinator.try_slot_claim(
                            session_id,
                            slot.expect("durable relation identity"),
                            mode,
                        ) {
                            Ok(Ok(())) => None,
                            Ok(Err(RelationClaimWait::Conflict(_))) => wanted,
                            Ok(Err(RelationClaimWait::AdmissionBusy)) => {
                                take_relation_grant(&mut state, session_id, table, id);
                                drop(admission);
                                self.wake.wait_for(&mut state, WAIT_SLICE);
                                continue;
                            }
                            Err(error) => {
                                take_relation_grant(&mut state, session_id, table, id);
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
                                id,
                            )
                        }
                        Some(contended) => {
                            take_relation_grant(&mut state, session_id, table, id);
                            Some(contended)
                        }
                    }
                }
            };
            drop(admission);
            if !wait {
                state.waiting_relations.remove(table, session_id);
                drop(state);
                self.wake.notify_all();
                return Ok(RelationGrantAttempt::Conflict);
            }
            if coordinator.is_none() {
                state.register_relation_wait(table, session_id, mode);
            }
            match cross_wait.register(&mut state, contended_claim) {
                Ok(true) => {
                    self.wake.notify_all();
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    state.waiting_relations.remove(table, session_id);
                    drop(state);
                    self.wake.notify_all();
                    return Err(error);
                }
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
        acquisition_id: u64,
    ) -> Result<RelationGrantAttempt, SQLError> {
        if let Some(identity) = identity {
            identity.retain();
        }
        state
            .waiting_relations
            .remove(request.table, request.session_id);
        if let Err(error) = wait.clear() {
            take_relation_grant(
                &mut state,
                request.session_id,
                request.table,
                acquisition_id,
            );
            drop(state);
            self.release_relation_claims(request.session_id, request.table, request.mode);
            self.wake.notify_all();
            return Err(error);
        }
        Ok(RelationGrantAttempt::Granted(acquisition_id))
    }
}

/// Take the specified acquisition if the session, savepoint and grant still exist.
fn take_relation_grant(
    state: &mut LockTable,
    session_id: u64,
    table: u64,
    acquisition_id: u64,
) -> Option<RelationLockMode> {
    let grants = state.relations.get_mut(&table)?;
    let owner = grants
        .iter()
        .position(|grant| grant.session_id == session_id)?;
    let acquisitions = &mut grants[owner].acquisitions;
    let index = acquisitions
        .iter()
        .position(|grant| grant.acquisition_id == acquisition_id)?;
    let removed = acquisitions.remove(index);
    if acquisitions.is_empty() {
        grants.remove(owner);
    }
    if grants.is_empty() {
        state.relations.remove(&table);
    }
    state.release_fast_path(session_id, table, removed);
    Some(removed.mode)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RelationGrantAttempt {
    Conflict,
    AlreadyHeld(u64),
    Granted(u64),
}

impl LockTable {
    /// Publish a mode after admission or transfer from its original owner.
    /// Its strong partition must remain pinned until the mode is released.
    pub(super) fn record_relation_grant(
        &mut self,
        table: u64,
        session_id: u64,
        mode: MarkedRelationMode,
    ) {
        if let Some(partition) = mode.strong_partition {
            self.fast_path.add_strong(partition);
        }
        let grants = self.relations.entry(table).or_default();
        if let Some(owner) = grants
            .iter_mut()
            .find(|grant| grant.session_id == session_id)
        {
            owner.acquisitions.push(mode);
        } else {
            grants.push(RelationLockGrant {
                session_id,
                acquisitions: vec![mode],
            });
        }
    }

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
        self.waiting_relations
            .register(table, session, mode, |wanted| {
                held.is_some_and(|grant| grant.conflicting_mode(wanted).is_some())
            });
    }
}

impl RowLockManager {
    fn try_grant_relation(
        &self,
        state: &mut LockTable,
        request: &RelationRequest<'_>,
        local_path: super::fastpath::RelationPath,
    ) -> RelationGrantAttempt {
        let RelationRequest {
            session_id,
            table,
            mode,
            mark,
            tuple_mark,
            ..
        } = *request;
        let grants = state.relations.entry(table).or_default();
        if mode > RelationLockMode::ShareUpdateExclusive {
            for grant in grants.iter_mut().flat_map(|held| &mut held.acquisitions) {
                grant.fastpath = false;
            }
        }
        let local_tag = local_path.local();
        let fastpath = !matches!(local_path, super::fastpath::RelationPath::SharedTable)
            && mode < RelationLockMode::ShareUpdateExclusive
            && local_tag.is_none_or(|tag| state.fast_path.accepts(session_id, tag))
            && !state.waiting_relations.has_strong_waiter(table)
            && !grants
                .iter()
                .flat_map(|held| &held.acquisitions)
                .any(|held| held.mode > RelationLockMode::ShareUpdateExclusive);
        let mut existing = None;
        for grant in grants.iter() {
            if grant.session_id == session_id {
                existing = Some(grant);
            } else if grant.conflicting_mode(mode).is_some() {
                return RelationGrantAttempt::Conflict;
            }
        }
        if let Some(held) = existing.and_then(|grant| {
            grant.acquisitions.iter().find(|acquisition| {
                acquisition.mode == mode || (tuple_mark && acquisition.mode > mode)
            })
        }) {
            return RelationGrantAttempt::AlreadyHeld(held.acquisition_id);
        }
        if state
            .waiting_relations
            .blockers(table, session_id, mode, |wanted| {
                existing.is_some_and(|grant| grant.conflicting_mode(wanted).is_some())
            })
            .next()
            .is_some()
        {
            return RelationGrantAttempt::Conflict;
        }
        let acquisition_id = self.next_acquisition.fetch_add(1, super::Ordering::Relaxed);
        if let Some(tag) = local_tag.filter(|_| fastpath) {
            let existing_slot = existing
                .is_some_and(|grant| grant.acquisitions.iter().any(|acquired| acquired.fastpath));
            state
                .fast_path
                .backends
                .entry(session_id)
                .or_default()
                .grant(tag, table, mode, existing_slot);
        }
        state.record_relation_grant(
            table,
            session_id,
            MarkedRelationMode {
                acquisition_id,
                mode,
                transaction_mark: Some(mark),
                fastpath,
                strong_partition: mode.strong_partition(local_path),
            },
        );
        RelationGrantAttempt::Granted(acquisition_id)
    }
}

#[cfg(test)]
mod tests;
