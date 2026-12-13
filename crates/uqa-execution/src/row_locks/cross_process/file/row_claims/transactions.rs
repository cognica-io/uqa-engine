//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction IDs of row marks shared by independently opened SQL backends.

use super::{
    table_error, ByteClaim, Change, ClaimIdentity, CoordinatorState, FileLockCoordinator,
    LockStrength, Mode, Owner, RowClaims, Slot, TableLock,
};
use crate::row_locks::{row_transactions::first_conflicting_xid, TransactionLockId};

pub(super) const STRENGTHS: [LockStrength; 4] = [
    LockStrength::ForKeyShare,
    LockStrength::ForShare,
    LockStrength::ForNoKeyUpdate,
    LockStrength::ForUpdate,
];

/// Each native claim has room for the original XID of every strength. Zero marks an unused slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RowMembers(pub(super) [u32; 4]);

pub(in crate::row_locks::cross_process::file) struct LiveBackend {
    pub(in crate::row_locks::cross_process::file) xid: Option<u32>,
}

impl FileLockCoordinator {
    /// Probe only registered backend XIDs. Tuple locks and subtransaction counts do not affect the work to take a snapshot.
    pub(in crate::row_locks::cross_process::file) fn oldest_backend_xid(
        &self,
        next: u32,
    ) -> Result<u32, String> {
        let mut state = self.state.lock();
        let candidates = Self::backend_xid_candidates(&state)?;
        if candidates.is_empty() {
            return Ok(next);
        }
        let lock = self.lock_row_claim_table(&mut state.rows)?;
        let mut oldest = next;
        for backend in candidates {
            let xid = backend.xid;
            let candidate = crate::row_locks::transaction_locks::older_xid(oldest, xid);
            if candidate != oldest
                && self.has_backend_claim(
                    &mut state.rows,
                    &lock,
                    ClaimIdentity::Transaction(TransactionLockId::Assigned(xid)),
                    Some((backend.owner.process, backend.owner.session)),
                )?
            {
                oldest = candidate;
            }
        }
        Ok(oldest)
    }

    fn has_backend_claim(
        &self,
        rows: &mut RowClaims,
        lock: &TableLock<'_>,
        identity: ClaimIdentity,
        owner: Option<(Owner, u64)>,
    ) -> Result<bool, String> {
        let mut alive = false;
        lock.table()
            .probe(identity, &mut |_, slot| {
                if let Slot::Live(entry) = slot {
                    if entry.identity == identity
                        && entry.row == Mode::Exclusive
                        && owner.is_none_or(|owner| owner == (entry.owner, entry.session))
                    {
                        alive |= self.row_claim_owner_alive(rows, entry.owner)?;
                    }
                }
                Ok(())
            })
            .map_err(|e| table_error("read backend claim from", &e))?;
        Ok(alive)
    }

    /// A live publication lease covers the registered process generation and session. A missing owner retires the row.
    pub(in crate::row_locks::cross_process::file) fn published_backend_xid(
        &self,
        rows: &mut RowClaims,
        key: crate::row_locks::activity_publication::BackendIdentity,
        xid: Option<u32>,
    ) -> Result<Option<LiveBackend>, String> {
        let lock = self.lock_row_claim_table(rows)?;
        let owner = key.owner.process;
        if !self
            .row_claim_owner_alive(rows, owner)
            .map_err(|error| table_error("observe backend in", &error))?
        {
            return Ok(None);
        }
        let holder = Some((owner, key.owner.session));
        if !self.has_backend_claim(
            rows,
            &lock,
            ClaimIdentity::BackendActivity(key.number),
            holder,
        )? {
            // The SQL row can also have been removed between reading it and taking the native lock.
            return Ok(None);
        }
        let assigned = if let Some(xid) = xid {
            self.has_backend_claim(
                rows,
                &lock,
                ClaimIdentity::Transaction(TransactionLockId::Assigned(xid)),
                holder,
            )?
            .then_some(xid)
        } else {
            None
        };
        Ok(Some(LiveBackend { xid: assigned }))
    }

    /// A cursor can outlive the session that selected its snapshot. Its process attachment owns the published horizon.
    pub(in crate::row_locks) fn publish_heap_xmin(&self, xmin: Option<u32>) -> Result<(), String> {
        let mut state = self.state.lock();
        let _claims = self.lock_row_claim_table(&mut state.rows)?;
        let (slot, _) = state.rows.attachment();
        super::table::write_process_xmin(&self.claim_file, slot, xmin)
            .map_err(|error| table_error("publish snapshot horizon in", &error))
    }

    pub(in crate::row_locks) fn oldest_heap_xmin(
        &self,
        mut oldest: u32,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<u32> {
        use uqa_storage::StorageBackendError;
        let mut state = self.state.lock();
        let claims = self
            .lock_row_claim_table(&mut state.rows)
            .map_err(StorageBackendError::Other)?;
        let table = claims.table();
        let read_error = |error| StorageBackendError::backend("read SQL snapshot horizon", error);
        for slot in 0..super::table::PROCESS_SLOT_COUNT {
            control.check()?;
            let Some((owner, xmin)) = table.process_xmin(slot).map_err(read_error)? else {
                break;
            };
            if xmin != 0
                && self
                    .row_claim_owner_alive(&mut state.rows, owner)
                    .map_err(read_error)?
            {
                oldest = crate::row_locks::transaction_locks::older_xid(oldest, xmin);
            }
        }
        Ok(oldest)
    }

    /// Capture only XIDs whose frame or released savepoint still has a live native owner. A crashed backend can leave both kinds of SQL registration behind.
    pub(in crate::row_locks) fn collect_running_xids(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
        running: &mut uqa_core::memory::BudgetedHashSet<u32>,
    ) -> uqa_storage::StorageBackendResult<()> {
        use super::super::backends::BackendOwner;
        use uqa_storage::StorageBackendError;
        let mut state = self.state.lock();
        let mut candidates = uqa_core::memory::BudgetedVec::new(control.memory());
        {
            let error = |error| {
                StorageBackendError::backend("read running transaction registrations", error)
            };
            let mut statement = state.relation_identities.connection().prepare_cached(
                "SELECT xid, owner_slot, owner_generation, session FROM lock_backend_xids JOIN lock_backends USING (backend_number)
                 UNION ALL
                 SELECT child, owner_slot, owner_generation, session FROM lock_subtransactions JOIN lock_backends USING (backend_number)
                 UNION ALL
                 SELECT xid,owner_slot,owner_generation,session FROM lock_prepared_xids",
            ).map_err(error)?;
            let mut rows = statement.query([]).map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                control.check()?;
                candidates.push((
                    row.get::<_, u32>(0).map_err(error)?,
                    BackendOwner::from_row(row).map_err(error)?,
                ))?;
            }
        }
        for &(xid, owner) in candidates.iter() {
            control.check()?;
            if self
                .active_xid_ancestor(&mut state, xid, Some((owner.process, owner.session)))
                .map_err(StorageBackendError::Other)?
                .is_some()
            {
                running.insert(xid)?;
            }
        }
        Ok(())
    }

    pub(in crate::row_locks) fn transaction_in_progress(&self, xid: u32) -> Result<bool, String> {
        Ok(self
            .active_xid_ancestor(&mut self.state.lock(), xid, None)?
            .is_some())
    }

    fn active_xid_ancestor(
        &self,
        state: &mut CoordinatorState,
        mut xid: u32,
        owner: Option<(Owner, u64)>,
    ) -> Result<Option<u32>, String> {
        loop {
            let lock = self.lock_row_claim_table(&mut state.rows)?;
            if self.has_backend_claim(
                &mut state.rows,
                &lock,
                ClaimIdentity::Transaction(TransactionLockId::Assigned(xid)),
                owner,
            )? {
                return Ok(Some(xid));
            }
            drop(lock);
            let Some(parent) = Self::subtransaction_parent(state, xid)? else {
                return Ok(None);
            };
            xid = parent;
        }
    }

    pub(in crate::row_locks) fn try_claim_row_member(
        &self,
        session: u64,
        claims: &[ByteClaim],
        member: (LockStrength, u32),
    ) -> Result<Result<(), ByteClaim>, String> {
        self.claim_rows_with_member(&mut self.state.lock(), session, claims, Some(member))
    }

    /// The first successful row mark in a frame gets its XID after it has secured the row.
    pub(in crate::row_locks) fn bind_row_member(
        &self,
        session: u64,
        relation: &[u8],
        doc_id: u64,
        strength: LockStrength,
        xid: u32,
    ) -> Result<(), String> {
        let mut state = self.state.lock();
        let identity = if let Some(key) = ClaimIdentity::key(relation, doc_id) {
            key
        } else {
            let slot = state
                .relation_identities
                .pinned_slot(relation)
                .ok_or("row mark lost its relation pin")?;
            ClaimIdentity::Relation {
                generation: state.relation_identities.pinned_generation(slot),
                doc_id,
            }
        };
        let rows = &mut state.rows;
        let before = rows.counts(session, identity);
        if !before.holds(strength) {
            return Err("transaction has no row mark of the requested strength".into());
        }
        let mut after = before;
        after.members.0[strength as usize] = xid;
        let change = Change {
            identity,
            before,
            after,
        };
        let mut lock = self.lock_row_claim_table(rows)?;
        let (placement, _) = self
            .place_row_claim(rows, &lock, session, &change)
            .map_err(|e| table_error("read", &e))?;
        if placement.own.is_none() {
            return Err("transaction row mark is missing from the native claim table".into());
        }
        self.store_row_claim(rows, &mut lock, session, &change, placement)
            .map_err(|e| table_error("write", &e))?;
        rows.set_counts(session, identity, after);
        Ok(())
    }

    pub(in crate::row_locks) fn blocking_row_xid(
        &self,
        session: u64,
        identity: ClaimIdentity,
        wanted: LockStrength,
    ) -> Result<Option<u32>, String> {
        let mut state = self.state.lock();
        let lock = self.lock_row_claim_table(&mut state.rows)?;
        let own = state.rows.owner.expect("attached claim table");
        let mut first = None;
        lock.table()
            .probe(identity, &mut |_, slot| {
                if let Slot::Live(entry) = slot {
                    if entry.identity == identity && (entry.owner, entry.session) != (own, session)
                    {
                        if let Some(xid) = first_conflicting_xid(
                            wanted,
                            STRENGTHS.into_iter().zip(entry.members.0),
                        ) {
                            if first.is_none_or(|(previous, _, _)| xid < previous)
                                && self.row_claim_owner_alive(&mut state.rows, entry.owner)?
                            {
                                first = Some((xid, entry.owner, entry.session));
                            }
                        }
                    }
                }
                Ok(())
            })
            .map_err(|e| table_error("read row members from", &e))?;
        let Some((xid, owner, holder)) = first else {
            return Ok(None);
        };
        drop(lock);
        self.active_xid_ancestor(&mut state, xid, Some((owner, holder)))
    }
}
