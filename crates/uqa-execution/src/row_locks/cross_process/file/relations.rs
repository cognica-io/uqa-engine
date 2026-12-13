//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Atomic admission for the eight `PostgreSQL` relation-lock conflict sets.

use super::super::{
    relation_byte_claims, relation_mode_claim, row_claim, ClaimIdentity, RelationClaimWait,
    RelationLockMode, RowByte,
};
use super::{lock_would_block, ByteClaim, CoordinatorState, FileLockCoordinator};

const RELATION_ADMISSION_BYTE: u64 = 14;

pub(super) mod identities;

/// Announce a strong acquisition before it can wait, so compatible weak modes use the shared lock table for its entire lifetime.
pub(in crate::row_locks) struct StrongRelationRequest<'a> {
    coordinator: &'a FileLockCoordinator,
    session: u64,
    claims: [ByteClaim; 2],
    count: usize,
}

fn strong_relation_claims(
    generation: u64,
    tag: Option<crate::row_locks::fastpath::FastPathTag>,
) -> ([ByteClaim; 2], usize) {
    let exact = row_claim(
        ClaimIdentity::StrongRelation(generation),
        RowByte::Row,
        false,
    );
    let partition = tag.map(|tag| {
        row_claim(
            ClaimIdentity::StrongPartition(tag.partition),
            RowByte::Row,
            false,
        )
    });
    (
        [exact, partition.unwrap_or(exact)],
        1 + usize::from(partition.is_some()),
    )
}

impl<'a> StrongRelationRequest<'a> {
    fn begin(
        coordinator: &'a FileLockCoordinator,
        session: u64,
        generation: u64,
        tag: Option<crate::row_locks::fastpath::FastPathTag>,
    ) -> Result<Self, uqa_sql::SQLError> {
        let (claims, count) = strong_relation_claims(generation, tag);
        coordinator
            .try_claim(session, &claims[..count])
            .map_err(uqa_sql::SQLError::Internal)?
            .map_err(|_| {
                uqa_sql::SQLError::Internal("shared strong-lock registration conflicted".into())
            })?;
        Ok(Self {
            coordinator,
            session,
            claims,
            count,
        })
    }
}

impl Drop for StrongRelationRequest<'_> {
    fn drop(&mut self) {
        self.coordinator
            .release(self.session, &self.claims[..self.count]);
    }
}

fn ownership_claims(
    state: &CoordinatorState,
    relation: u64,
    mode: RelationLockMode,
) -> ([ByteClaim; 3], usize) {
    let generation = state.relation_identities.pinned_generation(relation);
    let owner = row_claim(
        ClaimIdentity::RelationMode { generation, mode },
        RowByte::Row,
        false,
    );
    let (strong, count) = strong_relation_claims(
        generation,
        state
            .rows
            .tags
            .get(&generation)
            .and_then(|path| path.local()),
    );
    (
        [owner, strong[0], strong[1]],
        1 + if mode > RelationLockMode::ShareUpdateExclusive {
            count
        } else {
            0
        },
    )
}

struct Admission<'a> {
    coordinator: &'a FileLockCoordinator,
    active: bool,
}

impl Admission<'_> {
    fn release(&mut self) -> Result<(), String> {
        self.coordinator
            .apply_byte_mode(RELATION_ADMISSION_BYTE, Some(true), None)
            .map_err(|error| format!("release relation-lock admission: {error}"))?;
        self.active = false;
        Ok(())
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.release();
        }
    }
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn try_slot_claim(
        &self,
        session: u64,
        relation: u64,
        mode: RelationLockMode,
    ) -> Result<Result<(), RelationClaimWait>, String> {
        let mut state = self.state.lock();
        if let Err(error) = self.apply_byte_mode(RELATION_ADMISSION_BYTE, None, Some(true)) {
            return if lock_would_block(&error) {
                Ok(Err(RelationClaimWait::AdmissionBusy))
            } else {
                Err(format!("acquire relation-lock admission: {error}"))
            };
        }
        let mut admission = Admission {
            coordinator: self,
            active: true,
        };
        let result = self.try_admitted_relation(&mut state, session, relation, mode);
        if let Err(error) = admission.release() {
            if matches!(result, Ok(Ok(()))) {
                self.release_slot_claim(&mut state, session, relation, mode);
            }
            return Err(error);
        }
        result
    }

    /// Admit a relation mode against the holders in other processes. The caller retains the exact identity's slot across admission, holding and waiting; local session conflicts have already been checked by the lock manager.
    fn try_admitted_relation(
        &self,
        state: &mut CoordinatorState,
        session: u64,
        relation: u64,
        mode: RelationLockMode,
    ) -> Result<Result<(), RelationClaimWait>, String> {
        for held in RelationLockMode::ALL {
            if !mode.conflicts_with(held) {
                continue;
            }
            let claim = relation_mode_claim(relation, held, true);
            // POSIX locks belong to the process. An exclusive probe must preserve this process's own shared holders while still detecting foreign holders of the same byte.
            let previous = state
                .claims
                .get(&claim.offset)
                .and_then(super::ByteClaimCounts::mode);
            if let Err(error) = self.apply_byte_mode(claim.offset, previous, Some(true)) {
                return if lock_would_block(&error) {
                    Ok(Err(RelationClaimWait::Conflict(claim)))
                } else {
                    Err(format!("probe relation-lock holders: {error}"))
                };
            }
            if let Err(error) = self.apply_byte_mode(claim.offset, Some(true), previous) {
                Self::poison_relation_slot(state, claim.offset);
                return Err(format!("restore relation-lock holder after probe: {error}"));
            }
        }
        if self.earlier_relation_waiter(state, session, relation, mode)? {
            return Ok(Err(RelationClaimWait::Conflict(
                super::super::relation_wait_claim(relation, mode),
            )));
        }
        self.grant_relation(state, session, relation, mode)
    }

    /// A prepared transaction succeeds an admitted owner. Keep the same slot and
    /// mode continuously held while the journal is published. A waiter behind
    /// the original grant must not become a predecessor of its successor.
    pub(in crate::row_locks) fn inherit_slot_claim(
        &self,
        original: u64,
        successor: u64,
        relation: u64,
        mode: RelationLockMode,
    ) -> Result<(), String> {
        let mut state = self.state.lock();
        let claim = relation_mode_claim(relation, mode, false);
        if !state
            .holders
            .get(&claim.offset)
            .is_some_and(|owners| owners.contains(&original))
        {
            return Err("the preparing transaction has no matching relation grant".into());
        }
        self.grant_relation(&mut state, successor, relation, mode)?
            .map_err(|_| "an admitted relation grant could not be retained".to_owned())
    }

    fn grant_relation(
        &self,
        state: &mut CoordinatorState,
        session: u64,
        relation: u64,
        mode: RelationLockMode,
    ) -> Result<Result<(), RelationClaimWait>, String> {
        let held = relation_byte_claims(relation, mode);
        if let Err(conflict) = self.try_claim_in(state, session, &held)? {
            return Ok(Err(RelationClaimWait::Conflict(conflict)));
        }
        let (owners, count) = ownership_claims(state, relation, mode);
        let published = self
            .try_claim_rows(state, session, &owners[..count])
            .and_then(|result| {
                result.map_err(|_| "unexpected exclusive relation-owner entry".to_owned())
            });
        if let Err(error) = published {
            self.release_one(state, session, held[0]);
            return Err(error);
        }
        Ok(Ok(()))
    }

    fn release_slot_claim(
        &self,
        state: &mut CoordinatorState,
        session: u64,
        relation: u64,
        mode: RelationLockMode,
    ) {
        let (owners, count) = ownership_claims(state, relation, mode);
        self.release_rows(state, session, &owners[..count]);
        for claim in relation_byte_claims(relation, mode) {
            self.release_one(state, session, claim);
        }
    }
}

#[cfg(test)]
impl FileLockCoordinator {
    pub(in crate::row_locks::cross_process::file) fn try_relation_claim(
        &self,
        session: u64,
        relation: &[u8],
        mode: RelationLockMode,
    ) -> Result<Result<(), RelationClaimWait>, String> {
        let Some(slot) = self.try_pin_relation(relation)? else {
            return Ok(Err(RelationClaimWait::AdmissionBusy));
        };
        let result = self.try_slot_claim(session, slot, mode);
        if !matches!(result, Ok(Ok(()))) {
            self.unpin_relation(&mut self.state.lock(), relation);
        }
        result
    }
}

#[cfg(test)]
mod tests;
