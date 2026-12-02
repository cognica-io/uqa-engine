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

impl RowLockManager {
    /// Release the cross-process claims of `rows` in one coordinator release, which clears their holder slots under one slot metadata lock.
    pub(super) fn release_row_claims(&self, session_id: u64, rows: &[(RowLockKey, LockStrength)]) {
        if let Some(CrossAttachment::Active(coordinator)) = self.cross.as_ref() {
            let mut claims = Vec::with_capacity(rows.len() * 2);
            for (key, strength) in rows {
                let relation = self.relation_bytes(key.table);
                if let Some(identity) = coordinator.retained_row_identity(&relation, key.doc_id) {
                    claims.extend(row_byte_claims(identity, *strength));
                }
            }
            coordinator.release(session_id, &claims);
            for (key, _) in rows {
                coordinator.release_row_identity(&self.relation_bytes(key.table));
            }
        }
    }

    fn finish_row_wait(&self, mut state: MutexGuard<'_, LockTable>, session_id: u64) {
        state.waiting.remove(&session_id);
        state.advertised_waits.remove(&session_id);
        remove_inactive_versions(&mut state);
        drop(state);
        self.wake.notify_all();
    }

    pub fn acquire(&self, request: &LockRequest<'_>) -> Result<LockAcquire, SQLError> {
        let coordinator = self.coordinator()?;
        let retained = self.identities.retain(request.key.table);
        let relation = self.relation_bytes(request.key.table);
        let mut identity = coordinator
            .map(|coordinator| coordinator.pin_row(&relation, request.key.doc_id, request.cancel))
            .transpose()?;
        let claims = identity
            .as_ref()
            .map(|identity| row_byte_claims(identity.identity(), request.strength))
            .unwrap_or_default();
        let cross_wait = CrossWaitGuard::new(self, coordinator, request.session_id);
        let mut waited = false;
        let mut foreign_waited = false;
        let mut wait_started = None;
        loop {
            let mut state = self.state.lock();
            let checked = wait_started.map_or_else(
                || request.cancel.check(),
                |started| request.cancel.check_lock_wait(started),
            );
            if let Err(error) = checked {
                self.finish_row_wait(state, request.session_id);
                return Err(error.into());
            }
            let attempt = try_grant(
                &mut state,
                request,
                &self.next_acquisition,
                retained.as_ref(),
            );
            let contended_claim = match attempt {
                GrantAttempt::Granted(acquisition) => {
                    match claim_cross_process_bytes(&mut state, &cross_wait, &claims, acquisition) {
                        Ok(None) => {
                            state.waiting.remove(&request.session_id);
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
                    state
                        .waiting
                        .entry(request.session_id)
                        .or_default()
                        .insert(request.key, request.strength);
                    match state.resolve_wait(request.session_id) {
                        WaitResolution::Deadlock => {
                            self.finish_row_wait(state, request.session_id);
                            return Err(deadlock_detected());
                        }
                        WaitResolution::Reordered => {
                            self.wake.notify_all();
                            continue;
                        }
                        WaitResolution::Waiting => {}
                    }
                    if let Err(error) = cross_wait.register(&mut state, contended_claim) {
                        self.finish_row_wait(state, request.session_id);
                        return Err(error);
                    }
                    waited = true;
                    let started = *wait_started.get_or_insert_with(std::time::Instant::now);
                    let slice = request.cancel.lock_wait_slice(started, WAIT_SLICE);
                    self.wake.wait_for(&mut state, slice);
                }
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
    manager: &'a RowLockManager,
    coordinator: Option<&'a FileLockCoordinator>,
    session_id: u64,
    registered: std::cell::Cell<bool>,
}

impl<'a> CrossWaitGuard<'a> {
    pub(super) fn new(
        manager: &'a RowLockManager,
        coordinator: Option<&'a FileLockCoordinator>,
        session_id: u64,
    ) -> Self {
        Self {
            manager,
            coordinator,
            session_id,
            registered: std::cell::Cell::new(false),
        }
    }

    /// Publish a contended claim and follow its owners across processes, including other local sessions waiting on a foreign owner.
    pub(super) fn register(
        &self,
        state: &mut LockTable,
        claim: Option<ByteClaim>,
    ) -> Result<(), SQLError> {
        let (Some(coordinator), Some(claim)) = (self.coordinator, claim) else {
            return Ok(());
        };
        coordinator
            .register_wait(self.session_id, claim)
            .map_err(SQLError::Internal)?;
        state.advertised_waits.insert(self.session_id, claim);
        self.registered.set(true);
        let local_wait = |session: u64| state.advertised_waits.get(&session).copied();
        if coordinator
            .wait_cycle_reaches_session(self.session_id, claim, &local_wait)
            .map_err(SQLError::Internal)?
        {
            return Err(deadlock_detected());
        }
        Ok(())
    }

    pub(super) fn clear(&self, state: &mut LockTable) -> Result<(), SQLError> {
        if self.registered.get() {
            if let Some(coordinator) = self.coordinator {
                coordinator
                    .clear_wait(self.session_id)
                    .map_err(SQLError::Internal)?;
            }
            self.registered.set(false);
            state.advertised_waits.remove(&self.session_id);
        }
        Ok(())
    }
}

impl Drop for CrossWaitGuard<'_> {
    fn drop(&mut self) {
        if self.registered.get() {
            let _ = self.clear(&mut self.manager.state.lock());
        }
    }
}

/// Add the cross-process record-lock claims for one just-granted row acquisition. Only a new acquisition adds claims: re-acquiring an equal-or-weaker strength changes nothing another process could observe. A contended claim rolls the in-process grant back and reports the byte to wait on; an infrastructure failure rolls back and surfaces the error.
fn claim_cross_process_bytes(
    state: &mut LockTable,
    wait: &CrossWaitGuard<'_>,
    claims: &[ByteClaim],
    acquisition: Option<RowLockAcquisition>,
) -> Result<Option<ByteClaim>, SQLError> {
    let (Some(coordinator), Some(new_acquisition)) = (wait.coordinator, acquisition) else {
        wait.clear(state)?;
        return Ok(None);
    };
    match coordinator.try_claim(new_acquisition.session_id, claims) {
        Ok(Ok(())) => {
            if let Err(error) = wait.clear(state) {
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
