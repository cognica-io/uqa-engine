//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row-lock waits, cross-process claims, and deadlock detection.

use super::{
    remove_inactive_versions, rollback_grant, row_byte_claims, try_grant, ByteClaim,
    CrossAttachment, FileLockCoordinator, GrantAttempt, LockAcquire, LockRequest, LockStrength,
    LockTable, MutexGuard, RowLockAcquisition, RowLockKey, RowLockManager, SQLError,
    WaitResolution, WAIT_SLICE,
};

pub(super) type VersionLookup<'a> =
    dyn FnMut() -> Result<Option<super::TupleWaitTarget>, SQLError> + 'a;

impl RowLockManager {
    /// Cleanup visits each grant once, keeping all released strengths for one row together.
    pub(super) fn release_row_claims(&self, session_id: u64, rows: &[(RowLockKey, LockStrength)]) {
        if let Some(CrossAttachment::Active(coordinator)) = self.cross.as_ref() {
            coordinator.release_row_grants(session_id, &self.identities, rows);
        }
    }

    fn finish_row_wait(&self, mut state: MutexGuard<'_, LockTable>, session_id: u64) {
        state.clear_row_wait(session_id);
        remove_inactive_versions(&mut state);
        drop(state);
        self.wake.notify_all();
    }

    pub fn acquire(&self, request: &LockRequest<'_>) -> Result<LockAcquire, SQLError> {
        self.acquire_row(request, None, None)
    }

    /// Validate the wait under the same ownership snapshot as the grant.
    /// A failed directory read retires the waiter just like cancellation.
    fn row_admission(
        &self,
        request: &LockRequest<'_>,
        wait_started: Option<std::time::Instant>,
    ) -> Result<(super::prepared::Admission<'_>, MutexGuard<'_, LockTable>), SQLError> {
        let admission = match self.prepared_admission() {
            Ok(lease) => lease,
            Err(error) => {
                self.finish_row_wait(self.state.lock(), request.session_id);
                return Err(error);
            }
        };
        let state = self.state.lock();
        let checked = wait_started.map_or_else(
            || request.cancel.check(),
            |started| request.cancel.check_lock_wait(started),
        );
        if let Err(error) = checked {
            self.finish_row_wait(state, request.session_id);
            return Err(error.into());
        }

        Ok((admission, state))
    }

    /// Resolve the tuple's queue only after a blocking conflict.
    pub(super) fn acquire_row(
        &self,
        request: &LockRequest<'_>,
        mut version: Option<&mut VersionLookup<'_>>,
        xid: Option<u32>,
    ) -> Result<LockAcquire, SQLError> {
        let coordinator = self.coordinator()?;
        let transactional = version.is_some();
        let member = xid.map(|id| (request.strength, id));
        let retained = self.identities.retain(request.key.table);
        let relation = self.relation_bytes(request.key.table);
        let mut identity = coordinator
            .map(|coordinator| coordinator.pin_row(&relation, request.key.doc_id, request.cancel))
            .transpose()?;
        let claims = identity
            .as_ref()
            .map(|identity| row_byte_claims(identity.identity(), request.strength))
            .unwrap_or_default();
        let mut _tuple_wait = None;
        let cross_wait = CrossWaitGuard::new(coordinator, request.session_id);
        let mut waited = false;
        let mut foreign_waited = false;
        let mut wait_started = None;
        loop {
            let (admission, mut state) = self.row_admission(request, wait_started)?;
            let attempt = try_grant(
                &mut state,
                request,
                &self.next_acquisition,
                retained.as_ref(),
                xid,
            );
            let contended_claim = match attempt {
                GrantAttempt::Granted(acquisition) => {
                    match cross_wait.claim_row(&mut state, &claims, acquisition, member) {
                        Ok(None) => {
                            state.clear_row_wait(request.session_id);
                            remove_inactive_versions(&mut state);
                            if acquisition.is_some() {
                                if let Some(identity) = &mut identity {
                                    identity.retain();
                                }
                            }
                            return Ok(LockAcquire::Granted {
                                waited,
                                foreign_waited,
                                acquisition,
                            });
                        }
                        Ok(Some(contended)) => {
                            foreign_waited = true;
                            Some(contended)
                        }
                        Err(error) => {
                            self.finish_row_wait(state, request.session_id);
                            return Err(error);
                        }
                    }
                }
                GrantAttempt::Conflict => coordinator.and_then(|_| {
                    locally_contended_row_claim(&state, request.session_id, request.key, &claims)
                }),
            };
            drop(admission);
            match request.wait {
                uqa_sql::ast::LockWait::SkipLocked => {
                    self.finish_row_wait(state, request.session_id);
                    return Ok(LockAcquire::Skipped);
                }
                uqa_sql::ast::LockWait::NoWait => {
                    self.finish_row_wait(state, request.session_id);
                    return Err(lock_unavailable(request.relation));
                }
                uqa_sql::ast::LockWait::Block => {
                    if let Some(resolve) = version.take().filter(|_| {
                        !state.rows.get(&request.key).is_some_and(|grants| {
                            grants.iter().any(|g| g.session_id == request.session_id)
                        })
                    }) {
                        drop(state);
                        _tuple_wait = resolve()?
                            .map(|tag| self.acquire_tuple_queue(request, tag))
                            .transpose()?;
                        waited = true;
                        continue;
                    }
                    waited |= self.wait_for_row_claim(
                        state,
                        request,
                        &cross_wait,
                        contended_claim,
                        transactional,
                        &mut wait_started,
                    )?;
                }
            }
        }
    }

    /// A reordered queue can retry admission without sleeping.
    fn wait_for_row_claim(
        &self,
        mut state: MutexGuard<'_, LockTable>,
        request: &LockRequest<'_>,
        cross_wait: &CrossWaitGuard<'_>,
        contended: Option<ByteClaim>,
        transactional: bool,
        wait_started: &mut Option<std::time::Instant>,
    ) -> Result<bool, SQLError> {
        state
            .waiting
            .entry(request.session_id)
            .or_default()
            .insert(request.key, request.strength);
        match cross_wait.register_row(&mut state, request, contended, transactional) {
            Ok(true) => {
                self.wake.notify_all();
                Ok(false)
            }
            Ok(false) => {
                let started = *wait_started.get_or_insert_with(std::time::Instant::now);
                self.wake.wait_for(
                    &mut state,
                    request.cancel.lock_wait_slice(started, WAIT_SLICE),
                );
                Ok(true)
            }
            Err(error) => {
                self.finish_row_wait(state, request.session_id);
                Err(error)
            }
        }
    }
}

pub(super) fn deadlock_detected() -> SQLError {
    SQLError::Routine {
        sqlstate: "40P01".into(),
        message: "deadlock detected".into(),
    }
}

/// Advertises one session's cross-process wait for the duration of an acquisition and clears it on every exit path.
pub(super) struct CrossWaitGuard<'a> {
    coordinator: Option<&'a FileLockCoordinator>,
    session_id: u64,
    registered: std::cell::Cell<bool>,
}

impl<'a> CrossWaitGuard<'a> {
    pub(super) fn new(coordinator: Option<&'a FileLockCoordinator>, session_id: u64) -> Self {
        Self {
            coordinator,
            session_id,
            registered: std::cell::Cell::new(false),
        }
    }

    /// Add the cross-process record-lock claims for one just-granted row acquisition. Only a new acquisition adds claims: re-acquiring an equal-or-weaker strength changes nothing another process could observe. A contended claim rolls the in-process grant back and reports the byte to wait on; an infrastructure failure rolls back and surfaces the error.
    fn claim_row(
        &self,
        state: &mut LockTable,
        claims: &[ByteClaim],
        acquisition: Option<RowLockAcquisition>,
        member: Option<(LockStrength, u32)>,
    ) -> Result<Option<ByteClaim>, SQLError> {
        let (Some(coordinator), Some(new_acquisition)) = (self.coordinator, acquisition) else {
            self.clear()?;
            return Ok(None);
        };
        let native = match member {
            Some(member) => {
                coordinator.try_claim_row_member(new_acquisition.session_id, claims, member)
            }
            None => coordinator.try_claim(new_acquisition.session_id, claims),
        };
        match native {
            Ok(Ok(())) => {
                if let Err(error) = self.clear() {
                    coordinator.release(new_acquisition.session_id, claims);
                    rollback_grant(state, new_acquisition);
                    return Err(error);
                }
                Ok(None)
            }
            Ok(Err(contended)) => {
                rollback_grant(state, new_acquisition);
                Ok(Some(contended))
            }
            Err(error) => {
                rollback_grant(state, new_acquisition);
                Err(SQLError::Internal(error))
            }
        }
    }

    fn register_row(
        &self,
        state: &mut LockTable,
        request: &LockRequest<'_>,
        claim: Option<ByteClaim>,
        transactional: bool,
    ) -> Result<bool, SQLError> {
        if !transactional {
            return self.register(state, claim);
        }
        let xid = match (self.coordinator, claim.and_then(|c| c.row)) {
            (Some(coordinator), Some(row)) => coordinator
                .blocking_row_xid(request.session_id, row, request.strength)
                .map_err(SQLError::Internal)?
                .or_else(|| state.conflicting_row_xid(request)),
            (None, _) => state.conflicting_row_xid(request),
            _ => None,
        };
        let xid = xid.map(super::TransactionLockId::Assigned);
        if let Some(backend) = state.backends.get_mut(&request.session_id) {
            backend.wait_for_transaction(xid);
        }
        self.register(
            state,
            xid.map(super::transaction_locks::wait_claim).or(claim),
        )
    }

    /// Register the request in its owning queue. A changed order lets this worker retry admission immediately.
    pub(super) fn register(
        &self,
        state: &mut LockTable,
        claim: Option<ByteClaim>,
    ) -> Result<bool, SQLError> {
        let resolution = if let (Some(coordinator), Some(claim)) = (self.coordinator, claim) {
            coordinator
                .register_wait(self.session_id, claim)
                .map_err(SQLError::Internal)?;
            self.registered.set(true);
            coordinator
                .resolve_native_wait(self.session_id)
                .map_err(SQLError::Internal)?
        } else {
            state.resolve_wait(self.session_id)
        };
        match resolution {
            WaitResolution::Deadlock => {
                if let Some(backend) = state
                    .backends
                    .get(&self.session_id)
                    .and_then(|locks| locks.activity.as_ref())
                    .and_then(std::sync::Weak::upgrade)
                {
                    backend.deadlock_victim();
                }
                Err(deadlock_detected())
            }
            WaitResolution::Reordered => Ok(true),
            WaitResolution::Waiting => Ok(false),
        }
    }

    pub(super) fn clear(&self) -> Result<(), SQLError> {
        if self.registered.get() {
            if let Some(coordinator) = self.coordinator {
                coordinator
                    .clear_wait(self.session_id)
                    .map_err(SQLError::Internal)?;
            }
            self.registered.set(false);
        }
        Ok(())
    }
}

impl Drop for CrossWaitGuard<'_> {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

fn locally_contended_row_claim(
    state: &LockTable,
    session_id: u64,
    key: RowLockKey,
    wanted_claims: &[ByteClaim],
) -> Option<ByteClaim> {
    state.rows.get(&key)?.iter().find_map(|grant| {
        if grant.session_id == session_id {
            return None;
        }
        row_byte_claims(wanted_claims.first()?.row?, grant.effective_strength())
            .into_iter()
            .find_map(|held| {
                wanted_claims
                    .iter()
                    .copied()
                    .find(|wanted| byte_claims_conflict(*wanted, held))
            })
    })
}

fn byte_claims_conflict(wanted: ByteClaim, held: ByteClaim) -> bool {
    wanted.row == held.row && wanted.offset == held.offset && (wanted.write || held.write)
}

pub fn lock_unavailable(relation: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "55P03".into(),
        message: format!("could not obtain lock on row in relation \"{relation}\""),
    }
}
