//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Comparison key images have the same encryption and lifetime as the transient
//! database lock registry. Native process generations retire dead pins.

use super::{row_claims::Owner, FileLockCoordinator};
use uqa_sql::SQLError;

fn failure(error: rusqlite::Error) -> SQLError {
    SQLError::Internal(format!("comparison registry: {error}"))
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn comparison_keys<T>(
        &self,
        action: impl FnOnce(&rusqlite::Connection, Option<(u16, u32)>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let mut state = self.state.lock();
        let _metadata = self.wait_metadata().map_err(SQLError::Internal)?;
        let state = &mut *state;
        let connection = state.relation_identities.connection();
        let (slot, generation) = state.rows.attachment();
        let mut peers = connection
            .prepare_cached(
                "SELECT DISTINCT owner_slot, owner_generation FROM comparison_pins
             WHERE owner_slot<>?1 OR owner_generation<>?2",
            )
            .map_err(failure)?;
        let mut owners = peers.query((slot, generation)).map_err(failure)?;
        let mut retired = Vec::new();
        while let Some(row) = owners.next().map_err(failure)? {
            let owner = Owner {
                slot: row.get(0).map_err(failure)?,
                generation: row.get(1).map_err(failure)?,
            };
            if !self
                .backend_attachment_alive(&mut state.rows, owner)
                .map_err(SQLError::Internal)?
            {
                retired.push(owner);
            }
        }
        drop(owners);
        for owner in retired {
            connection
                .execute(
                    "DELETE FROM comparison_pins WHERE owner_slot=?1 AND owner_generation=?2",
                    (owner.slot, owner.generation),
                )
                .map_err(failure)?;
        }
        action(connection, Some((slot, generation)))
    }
}
