//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transfer live weak relation grants when the first strong request enters the shared claim table.

use super::{ClaimIdentity, FileLockCoordinator, Owner, RowClaims, Slot, TableLock};
use crate::row_locks::RelationLockMode;

const WEAK: [RelationLockMode; 3] = [
    RelationLockMode::AccessShare,
    RelationLockMode::RowShare,
    RelationLockMode::RowExclusive,
];

fn holds_slot(
    lock: &TableLock<'_>,
    owner: Owner,
    session: u64,
    generation: u64,
) -> std::io::Result<bool> {
    for mode in WEAK {
        let identity = ClaimIdentity::RelationMode { generation, mode };
        let mut held = false;
        lock.table().probe(identity, &mut |_, slot| {
            if let Slot::Live(entry) = slot {
                held |= entry.identity == identity
                    && entry.owner == owner
                    && entry.session == session
                    && entry.fastpath;
            }
            Ok(())
        })?;
        if held {
            return Ok(true);
        }
    }
    Ok(false)
}

impl RowClaims {
    pub(super) fn release_relation_fast_path(
        &mut self,
        lock: &TableLock<'_>,
        session: u64,
        generation: u64,
        mode: RelationLockMode,
    ) -> std::io::Result<()> {
        if let Some(backend) = self.fast_path.get_mut(&session) {
            let owner = self.owner.expect("attached to the row claim table");
            backend.release(generation, mode, |id| holds_slot(lock, owner, session, id))?;
            if backend.is_empty() {
                self.fast_path.remove(&session);
            }
        }
        Ok(())
    }
}

impl FileLockCoordinator {
    pub(super) fn relation_fastpath_on_grant(
        &self,
        rows: &mut RowClaims,
        lock: &TableLock<'_>,
        session: u64,
        identity: ClaimIdentity,
    ) -> std::io::Result<(bool, bool)> {
        let table = lock.table();
        match identity {
            ClaimIdentity::StrongRelation(generation) => {
                for mode in WEAK {
                    let weak = ClaimIdentity::RelationMode { generation, mode };
                    table.probe(weak, &mut |index, slot| {
                        if let Slot::Live(mut entry) = slot {
                            if entry.identity == weak && entry.fastpath {
                                entry.fastpath = false;
                                table.write(index, &Slot::Live(entry))?;
                            }
                        }
                        Ok(())
                    })?;
                }
                Ok((false, false))
            }
            ClaimIdentity::RelationMode { generation, mode }
                if mode < RelationLockMode::ShareUpdateExclusive =>
            {
                let path = rows.tags.get(&generation);
                if matches!(
                    path,
                    Some(crate::row_locks::fastpath::RelationPath::SharedTable)
                ) {
                    return Ok((false, false));
                }
                let tag = path.and_then(|path| path.local());
                if tag.is_some_and(|tag| {
                    rows.fast_path
                        .get(&session)
                        .is_some_and(|backend| !backend.has_room(tag))
                }) {
                    return Ok((false, false));
                }
                let strong = tag.map_or(ClaimIdentity::StrongRelation(generation), |tag| {
                    ClaimIdentity::StrongPartition(tag.partition)
                });
                let mut eligible = true;
                table.probe(strong, &mut |_, slot| {
                    if let Slot::Live(entry) = slot {
                        if entry.identity == strong
                            && self.row_claim_owner_alive(rows, entry.owner)?
                        {
                            eligible = false;
                        }
                    }
                    Ok(())
                })?;
                let existing_slot = eligible
                    && tag.is_some()
                    && rows
                        .fast_path
                        .get(&session)
                        .is_some_and(|backend| backend.originally_held(generation))
                    && holds_slot(
                        lock,
                        rows.owner.expect("attached to the row claim table"),
                        session,
                        generation,
                    )?;
                Ok((eligible, existing_slot))
            }
            _ => Ok((false, false)),
        }
    }
}
