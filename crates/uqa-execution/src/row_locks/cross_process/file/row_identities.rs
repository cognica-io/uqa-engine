//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-scoped pins for exact row addresses; key reservations already carry their complete fixed identity.

use super::super::{row_byte_claims, ClaimIdentity};
use super::{FileLockCoordinator, RelationIdentityLease};
use crate::row_locks::{
    identity_registry::IdentityRegistry, LockRelationIdentity, LockStrength, RowLockKey,
};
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
            let relation = registry
                .identity(table)
                .expect("retained row lock identity");
            let identity = match relation {
                LockRelationIdentity::KeyReservation(digest) => {
                    ClaimIdentity::Key { digest, doc_id }
                }
                relation => {
                    let name = relation.stable_bytes();
                    let slot = state
                        .relation_identities
                        .pinned_slot(&name)
                        .expect("held relation pin");
                    let generation = state.relation_identities.pinned_generation(slot);
                    pins.push((name, group.len()));
                    ClaimIdentity::Relation { generation, doc_id }
                }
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
        relation: &'a [u8],
        doc_id: u64,
        cancel: &CancellationToken,
    ) -> Result<RowIdentityLease<'a>, SQLError> {
        cancel.check()?;
        if let Some(identity) = ClaimIdentity::key(relation, doc_id) {
            return Ok(RowIdentityLease {
                identity,
                relation: None,
            });
        }
        let relation = self.pin_relation(relation, cancel)?;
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
