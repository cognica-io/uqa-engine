//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-scoped pins for exact row addresses; key reservations already carry their complete fixed identity.

use super::super::{row_byte_claims, ClaimIdentity, RowRelation};
use super::{FileLockCoordinator, RelationIdentityLease};
use crate::row_locks::{identity_registry::IdentityRegistry, LockStrength, RowLockKey};
use uqa_core::CancellationToken;
use uqa_sql::SQLError;

pub(in crate::row_locks) struct RowIdentityLease<'a> {
    identity: ClaimIdentity,
    relation: Option<RelationIdentityLease<'a>>,
}

impl RowIdentityLease<'_> {
    pub(in crate::row_locks) fn identity(&self) -> ClaimIdentity {
        self.identity
    }
    pub(in crate::row_locks) fn retain(&mut self) {
        if let Some(relation) = &mut self.relation {
            relation.retain();
        }
    }
}

impl RowRelation {
    pub(super) fn pinned(
        &self,
        state: &super::CoordinatorState,
        doc_id: u64,
    ) -> Option<ClaimIdentity> {
        match self {
            Self::Reservation(digest) => Some(ClaimIdentity::Key {
                digest: *digest,
                doc_id,
            }),
            Self::Named(name) => {
                let slot = state.relation_identities.pinned_slot(name)?;
                Some(ClaimIdentity::Relation {
                    generation: state.relation_identities.pinned_generation(slot),
                    doc_id,
                })
            }
        }
    }
}

impl FileLockCoordinator {
    /// Release one session's grants, grouped by the manager's unique row keys. Other processes see the updated claims before their relation pins can be reused.
    pub(in crate::row_locks) fn release_row_grants(
        &self,
        session: u64,
        registry: &IdentityRegistry,
        rows: &[(RowLockKey, LockStrength)],
    ) {
        if rows.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        let mut claims = Vec::with_capacity(2 * rows.len());
        let mut pins = Vec::new();
        for group in rows.chunk_by(|left, right| left.0 == right.0) {
            let RowLockKey { table, doc_id } = group[0].0;
            let relation = RowRelation::from(
                registry
                    .identity(table)
                    .expect("retained row lock identity"),
            );
            let identity = relation.pinned(&state, doc_id).expect("held row identity");
            if let RowRelation::Named(name) = relation {
                pins.push((name, group.len()));
            };
            for (_, strength) in group {
                claims.extend(row_byte_claims(identity, *strength));
            }
        }
        self.release_rows(&mut state, session, &claims);
        for (name, count) in pins {
            for _ in 0..count {
                self.unpin_relation(&mut state, &name);
            }
        }
    }

    pub(in crate::row_locks) fn pin_row<'a>(
        &'a self,
        relation: &'a RowRelation,
        doc_id: u64,
        cancel: &CancellationToken,
    ) -> Result<RowIdentityLease<'a>, SQLError> {
        cancel.check()?;
        let relation = match relation {
            RowRelation::Reservation(digest) => {
                return Ok(RowIdentityLease {
                    identity: ClaimIdentity::Key {
                        digest: *digest,
                        doc_id,
                    },
                    relation: None,
                })
            }
            RowRelation::Named(name) => self.pin_relation(name, cancel)?,
        };
        let identity = ClaimIdentity::Relation {
            generation: relation.generation(),
            doc_id,
        };
        Ok(RowIdentityLease {
            identity,
            relation: Some(relation),
        })
    }
}

#[cfg(test)]
mod tests;
