//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transfer live weak relation grants when the first strong request enters the shared claim table.

use super::{ClaimIdentity, FileLockCoordinator, RowClaims, Slot, TableLock};
use crate::row_locks::RelationLockMode;

impl FileLockCoordinator {
    pub(super) fn relation_fastpath_on_grant(
        &self,
        rows: &mut RowClaims,
        lock: &TableLock<'_>,
        identity: ClaimIdentity,
    ) -> std::io::Result<bool> {
        let table = lock.table();
        match identity {
            ClaimIdentity::StrongRelation(generation) => {
                for mode in [
                    RelationLockMode::AccessShare,
                    RelationLockMode::RowShare,
                    RelationLockMode::RowExclusive,
                ] {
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
                Ok(false)
            }
            ClaimIdentity::RelationMode { generation, mode }
                if mode < RelationLockMode::ShareUpdateExclusive =>
            {
                let strong = ClaimIdentity::StrongRelation(generation);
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
                Ok(eligible)
            }
            _ => Ok(false),
        }
    }
}
