//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row marks retain the transaction that acquired each strength, including upgrades below a savepoint.

use super::{
    lock_strengths_conflict, LockAcquire, LockRequest, LockStrength, LockTable, RowLockAcquisition,
    RowLockManager, SQLError, TupleWaitTarget,
};

pub(super) fn first_conflicting_xid(
    wanted: LockStrength,
    members: impl Iterator<Item = (LockStrength, u32)>,
) -> Option<u32> {
    members
        .filter_map(|(strength, xid)| {
            (xid != 0 && lock_strengths_conflict(strength, wanted)).then_some(xid)
        })
        .min()
}

impl RowLockManager {
    /// Allocate an XID only after a new row mark succeeds. Most marks can publish the frame's existing XID with their first native claim.
    pub fn acquire_transaction_row<T: Into<TupleWaitTarget>>(
        &self,
        request: &LockRequest<'_>,
        xid: Option<u32>,
        mut version: impl FnMut() -> Result<Option<T>, SQLError>,
        assign_xid: impl FnOnce() -> Result<Option<u32>, SQLError>,
    ) -> Result<LockAcquire, SQLError> {
        let mut target = || Ok(version()?.map(Into::into));
        let outcome = self.acquire_row(request, Some(&mut target), xid)?;
        if let (
            None,
            LockAcquire::Granted {
                acquisition: Some(acquisition),
                ..
            },
        ) = (xid, outcome)
        {
            if let Err(error) = assign_xid().and_then(|assigned| {
                if let Some(xid) = assigned {
                    self.bind_row_member(acquisition, xid)?;
                }
                Ok(())
            }) {
                self.rollback_acquisition(acquisition);
                return Err(error);
            }
        }
        Ok(outcome)
    }

    /// The first acquisition covering this strength owns the physical row mark, including when its savepoint has committed into a parent transaction.
    pub fn granted_row_xid(
        &self,
        session_id: u64,
        key: super::RowLockKey,
        strength: LockStrength,
    ) -> Option<std::num::NonZeroU32> {
        let state = self.state.lock();
        let owner = state
            .rows
            .get(&key)?
            .iter()
            .find(|grant| grant.session_id == session_id)?;
        owner
            .acquisitions
            .iter()
            .find(|mark| mark.strength >= strength)
            .and_then(|mark| mark.xid)
            .and_then(std::num::NonZeroU32::new)
    }

    fn bind_row_member(&self, acquisition: RowLockAcquisition, xid: u32) -> Result<(), SQLError> {
        let mut state = self.state.lock();
        let marked = state
            .rows
            .get_mut(&acquisition.key)
            .and_then(|owners| {
                owners
                    .iter_mut()
                    .find(|g| g.session_id == acquisition.session_id)
            })
            .and_then(|owner| {
                owner
                    .acquisitions
                    .iter_mut()
                    .find(|m| m.acquisition_id == acquisition.acquisition_id)
            })
            .ok_or_else(|| {
                SQLError::Internal("row mark retired before transaction assignment".into())
            })?;
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .bind_row_member(
                    acquisition.session_id,
                    &self
                        .identities
                        .identity(acquisition.key.table)
                        .expect("retained row lock identity")
                        .into(),
                    acquisition.key.doc_id,
                    marked.strength,
                    xid,
                )
                .map_err(SQLError::Internal)?;
        }
        marked.xid = Some(xid);
        Ok(())
    }
}

impl LockTable {
    pub(super) fn conflicting_row_xid(&self, request: &LockRequest<'_>) -> Option<u32> {
        let (xid, owner) = self
            .rows
            .get(&request.key)?
            .iter()
            .filter(|grant| grant.session_id != request.session_id)
            .filter_map(|grant| {
                let members = grant
                    .acquisitions
                    .iter()
                    .filter_map(|mark| Some((mark.strength, mark.xid?)));
                first_conflicting_xid(request.strength, members).map(|xid| (xid, grant.session_id))
            })
            .min()?;
        // A detached owner has no backend. Its grant names the top-level XID.
        self.backends
            .get(&owner)
            .map_or(Some(xid), |backend| backend.active_ancestor(xid))
    }

    pub(super) fn clear_row_wait(&mut self, session: u64) {
        self.waiting.remove(&session);
        if let Some(backend) = self.backends.get_mut(&session) {
            backend.wait = None;
        }
    }
}
