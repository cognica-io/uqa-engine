//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable grants retained between the two transaction boundaries.
//! Local relation numbers and session identifiers never enter the durable image.

use super::super::{
    cross_process::RelationClaimWait,
    fastpath::RelationPath,
    grants::{LockGrant, MarkedStrength},
    identity_registry::Retained,
    relation::MarkedRelationMode,
    row_byte_claims,
    transaction_locks::native_claim,
    CrossAttachment, LockRelationIdentity, LockTarget, RelationLockMode, RowLockKey,
    RowLockManager, TransactionLockId, VirtualTransactionId, WAIT_SLICE,
};
use serde::{Deserialize, Serialize};
use std::sync::{atomic::Ordering, Arc};
use uqa_sql::{ast::LockStrength, SQLError};
use uqa_storage::two_phase::PreparedTransaction;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    pub header: Arc<PreparedTransaction>,
    pub(crate) virtual_id: VirtualTransactionId,
    xids: Vec<u32>,
    relations: Vec<(LockRelationIdentity, RelationLockMode)>,
    rows: Vec<(LockRelationIdentity, uqa_core::DocId, LockStrength)>,
}

pub(super) struct Registered {
    pub participant: Arc<Participant>,
    pub session: u64,
    identities: Vec<Arc<Retained>>,
}

impl Participant {
    pub(super) fn capture(
        locks: &RowLockManager,
        session: u64,
        header: PreparedTransaction,
    ) -> Result<Self, SQLError> {
        let state = locks.state.lock();
        let backend = state
            .backends
            .get(&session)
            .ok_or_else(|| SQLError::Internal("missing preparing transaction owner".into()))?;
        let virtual_id = backend
            .transaction_ids()
            .find_map(|id| match id {
                TransactionLockId::Virtual(id) => Some(id),
                TransactionLockId::Assigned(_) => None,
            })
            .ok_or_else(|| SQLError::Internal("missing virtual transaction at PREPARE".into()))?;
        let xids = backend.running_xids().collect::<Vec<_>>();
        if !xids.contains(&header.transaction.get()) {
            return Err(SQLError::Internal(
                "preparing transaction has no XID lock".into(),
            ));
        }
        let identity = |table| {
            locks.identities.identity(table).ok_or_else(|| {
                SQLError::Internal("preparing transaction lost a lock identity".into())
            })
        };
        let mut relations = Vec::new();
        for (&table, grants) in &state.relations {
            for grant in grants.iter().filter(|g| g.session_id == session) {
                let owner = identity(table)?;
                // The backend writer lock serializes the current physical publisher.
                // A detached transaction retains its data and catalog grants.
                if matches!(owner, LockRelationIdentity::BackendWriter) {
                    continue;
                }
                for held in &grant.acquisitions {
                    if held.transaction_mark.is_some() {
                        relations.push((owner.clone(), held.mode));
                    }
                }
            }
        }
        let mut rows = Vec::new();
        for (key, grants) in &state.rows {
            if let Some(grant) = grants.iter().find(|g| g.session_id == session) {
                rows.push((identity(key.table)?, key.doc_id, grant.effective_strength()));
            }
        }
        Ok(Self {
            header: Arc::new(header),
            virtual_id,
            xids,
            relations,
            rows,
        })
    }

    pub(super) fn xids(&self) -> impl Iterator<Item = u32> + '_ {
        self.xids.iter().copied()
    }

    pub(super) fn holds(&self, xid: u32) -> bool {
        self.xids.contains(&xid)
    }

    pub(crate) fn visible_locks(
        &self,
    ) -> impl Iterator<Item = (LockTarget, RelationLockMode)> + '_ {
        let xid =
            LockTarget::Transaction(TransactionLockId::Assigned(self.header.transaction.get()));
        std::iter::once((xid, RelationLockMode::Exclusive)).chain(self.relations.iter().filter_map(
            |(identity, mode)| Some((LockTarget::relation(&identity.stable_bytes())?, *mode)),
        ))
    }

    /// Install grants while the original transaction still owns its locks, or
    /// before startup admits clients. Never put a grant in the release table
    /// until the same owner holds its native claim and identity lease.
    pub(super) fn register(
        self: Arc<Self>,
        locks: &RowLockManager,
        original: Option<u64>,
    ) -> Result<Staged<'_>, SQLError> {
        let session = locks.allocate_session();
        let coordinator = locks.coordinator()?;
        if let Some(native) = coordinator {
            native
                .claim_transaction(
                    session,
                    TransactionLockId::Assigned(self.header.transaction.get()),
                )
                .map_err(SQLError::Internal)?;
        }
        let mut staged = Staged {
            locks,
            owner: Some(Registered {
                session,
                identities: Vec::with_capacity(self.relations.len() + self.rows.len()),
                participant: self,
            }),
        };
        staged
            .owner
            .as_mut()
            .expect("pending participant")
            .install(locks, original)?;
        Ok(staged)
    }

    fn xid_claim(&self) -> super::super::ByteClaim {
        native_claim(TransactionLockId::Assigned(self.header.transaction.get()))
    }
}

/// Own provisional grants until the journal and the entire recovered set have
/// been accepted. A partial installation unwinds through normal lock cleanup.
pub(super) struct Staged<'a> {
    locks: &'a RowLockManager,
    owner: Option<Registered>,
}

impl Staged<'_> {
    pub(super) fn complete(mut self) -> Registered {
        self.owner.take().expect("pending participant")
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if let Some(held) = self.owner.take() {
            held.release(self.locks);
        }
    }
}

fn conflict() -> SQLError {
    SQLError::Routine {
        sqlstate: "55P03".into(),
        message: "could not obtain prepared transaction locks".into(),
    }
}

impl Registered {
    pub(super) fn release(self, locks: &RowLockManager) {
        locks.release_session(self.session);
        if let Some(CrossAttachment::Active(native)) = locks.cross.as_ref() {
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            native.retire_prepared_xids(self.session);
            native.release(self.session, &[self.participant.xid_claim()]);
        }
    }

    fn install(&mut self, locks: &RowLockManager, original: Option<u64>) -> Result<(), SQLError> {
        let session = self.session;
        let coordinator = locks.coordinator()?;
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = coordinator {
            native
                .register_prepared_xids(
                    session,
                    self.participant.header.transaction.get(),
                    self.participant.xids(),
                )
                .map_err(SQLError::Internal)?;
        }
        let cancel = uqa_core::CancellationToken::new();
        let mut intern = |identity: &LockRelationIdentity| {
            let retained = locks.identities.temporary(identity.clone());
            let table = retained.table;
            self.identities.push(retained);
            table
        };
        let next = || locks.next_acquisition.fetch_add(1, Ordering::Relaxed);
        for (identity, mode) in &self.participant.relations {
            let table = intern(identity);
            let relation = identity.stable_bytes();
            let strong_partition = if let Some(native) = coordinator {
                let mut pin = native.pin_relation(&relation, &cancel)?;
                if let Some(owner) = original {
                    native
                        .inherit_slot_claim(owner, session, pin.slot(), *mode)
                        .map_err(SQLError::Internal)?;
                } else {
                    loop {
                        match native
                            .try_slot_claim(session, pin.slot(), *mode)
                            .map_err(SQLError::Internal)?
                        {
                            Ok(()) => break,
                            Err(RelationClaimWait::AdmissionBusy) => std::thread::sleep(WAIT_SLICE),
                            Err(RelationClaimWait::Conflict(_)) => return Err(conflict()),
                        }
                    }
                }
                pin.retain();
                None
            } else {
                mode.strong_partition(RelationPath::of(&relation))
            };
            locks.state.lock().record_relation_grant(
                table,
                session,
                MarkedRelationMode {
                    acquisition_id: next(),
                    mode: *mode,
                    transaction_mark: None,
                    fastpath: false,
                    strong_partition,
                },
            );
        }
        let xid = self.participant.header.transaction.get();
        for (identity, doc_id, strength) in &self.participant.rows {
            let key = RowLockKey {
                table: intern(identity),
                doc_id: *doc_id,
            };
            if let Some(native) = coordinator {
                let relation = identity.stable_bytes();
                let mut pin = native.pin_row(&relation, *doc_id, &cancel)?;
                let claims = row_byte_claims(pin.identity(), *strength);
                native
                    .try_claim_row_member(session, &claims, (*strength, xid))
                    .map_err(SQLError::Internal)?
                    .map_err(|_| conflict())?;
                pin.retain();
            }
            locks
                .state
                .lock()
                .rows
                .entry(key)
                .or_default()
                .push(LockGrant::new(
                    session,
                    locks.identities.retain(key.table),
                    MarkedStrength {
                        acquisition_id: next(),
                        strength: *strength,
                        mark: 0,
                        xid: Some(xid),
                    },
                ));
        }
        Ok(())
    }
}
