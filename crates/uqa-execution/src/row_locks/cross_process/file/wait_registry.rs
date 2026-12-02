//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A session's wait descriptor is indexed in the database's transient registry. Its native lease lasts only for the actual wait, including when the process exits during a wait.

use super::super::{ByteClaim, ClaimIdentity, PROCESS_LIVENESS_BASE};
use super::{lock_would_block, CoordinatorState, FileLockCoordinator, SLOT_METADATA_LOCK_BYTE};
use rusqlite::{params, Connection, OptionalExtension};
use uqa_storage::native_file::{lock_byte, try_lock_byte, unlock_byte};

const WAIT_LEASE_BASE: u64 = PROCESS_LIVENESS_BASE + (1 << 16);

pub(super) struct ActiveWait {
    id: i64,
    claim: ByteClaim,
    generation: u64,
    started: i64,
}

fn registry_error(error: rusqlite::Error) -> String {
    format!("access native wait registry: {error}")
}

fn lease_byte(id: i64) -> Result<u64, String> {
    u64::try_from(id)
        .ok()
        .filter(|id| *id != 0)
        .and_then(|id| WAIT_LEASE_BASE.checked_add(id))
        .filter(|byte| super::super::OffsetWidth::try_from(*byte).is_ok())
        .ok_or_else(|| "native wait lease address out of range".to_owned())
}

pub(super) fn attach(
    connection: &Connection,
    (slot, generation): (u16, u32),
) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS lock_waits (
            id INTEGER PRIMARY KEY, native_pid INTEGER NOT NULL, session INTEGER NOT NULL,
            owner_slot INTEGER NOT NULL, owner_generation INTEGER NOT NULL,
            address INTEGER NOT NULL, write_access INTEGER NOT NULL, identity BLOB,
            relation_generation INTEGER NOT NULL, started INTEGER NOT NULL,
            UNIQUE(native_pid,session)
         );
         CREATE TRIGGER IF NOT EXISTS retire_backend_wait AFTER DELETE ON lock_backends
         BEGIN
            DELETE FROM lock_waits WHERE native_pid=OLD.native_pid AND session=OLD.session
                AND owner_slot=OLD.owner_slot AND owner_generation=OLD.owner_generation;
         END;",
        )
        .map_err(registry_error)?;
    connection
        .execute(
            "DELETE FROM lock_waits WHERE (native_pid=?1 OR owner_slot=?2)
             AND (owner_slot<>?2 OR owner_generation<>?3)",
            params![std::process::id(), slot, generation],
        )
        .map_err(registry_error)?;
    Ok(())
}

/// A descriptor and its lease change under the same metadata byte, so a reader cannot inspect a reassigned lease.
struct Metadata<'a>(&'a std::fs::File);

impl Drop for Metadata<'_> {
    fn drop(&mut self) {
        let _ = unlock_byte(self.0, SLOT_METADATA_LOCK_BYTE);
    }
}

impl FileLockCoordinator {
    fn wait_metadata(&self) -> Result<Metadata<'_>, String> {
        lock_byte(&self.file, SLOT_METADATA_LOCK_BYTE, true)
            .map_err(|error| format!("lock native wait metadata: {error}"))?;
        Ok(Metadata(&self.file))
    }

    pub(in crate::row_locks) fn register_wait(
        &self,
        session: u64,
        claim: ByteClaim,
    ) -> Result<(), String> {
        let mut state = self.state.lock();
        let generation = Self::local_relation_generation(&state, claim.offset);
        let active = state.waits.get(&session);
        if active.is_some_and(|w| w.claim == claim && w.generation == generation) {
            return Ok(());
        }
        let started = active.map_or_else(uqa_core::clock_timestamp_micros, |w| w.started);
        let already_waiting = active.is_some();
        let _metadata = self.wait_metadata()?;
        self.publish_pending_holders(&mut state);
        let (slot, owner_generation) = state.rows.attachment();
        let id: i64 = state.relation_identities.connection().query_row(
            "INSERT INTO lock_waits
                (native_pid,session,owner_slot,owner_generation,address,write_access,identity,relation_generation,started)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(native_pid,session) DO UPDATE SET
                owner_slot=excluded.owner_slot, owner_generation=excluded.owner_generation,
                address=excluded.address, write_access=excluded.write_access, identity=excluded.identity,
                relation_generation=excluded.relation_generation, started=excluded.started
             RETURNING id",
            params![std::process::id(),session.cast_signed(),slot,owner_generation,claim.offset.cast_signed(),
                claim.write,claim.row.map(ClaimIdentity::encode).as_ref().map(<[_; 48]>::as_slice),
                generation.cast_signed(),started],
            |row| row.get(0)
        ).map_err(registry_error)?;
        if !already_waiting {
            try_lock_byte(&self.file, lease_byte(id)?, true)
                .map_err(|error| format!("acquire native wait lease: {error}"))?;
        }
        state.waits.insert(
            session,
            ActiveWait {
                id,
                claim,
                generation,
                started,
            },
        );
        Ok(())
    }

    pub(in crate::row_locks) fn clear_wait(&self, session: u64) -> Result<(), String> {
        let mut state = self.state.lock();
        if let Some(active) = state.waits.get(&session) {
            // Its row belongs to the session and can be reused on the next wait. Releasing the lease retires the wait without a SQLite write.
            unlock_byte(&self.file, lease_byte(active.id)?)
                .map_err(|error| format!("release native wait lease: {error}"))?;
            state.waits.remove(&session);
        }
        Ok(())
    }

    fn wait_lease_active(
        &self,
        state: &CoordinatorState,
        pid: u32,
        session: u64,
        id: i64,
    ) -> Result<bool, String> {
        if pid == std::process::id() {
            return Ok(state
                .waits
                .get(&session)
                .is_some_and(|active| active.id == id));
        }
        let offset = lease_byte(id)?;
        match try_lock_byte(&self.file, offset, false) {
            Ok(()) => unlock_byte(&self.file, offset)
                .map(|()| false)
                .map_err(|error| format!("release native wait observation: {error}")),
            Err(error) if lock_would_block(&error) => Ok(true),
            Err(error) => Err(format!("observe native wait lease: {error}")),
        }
    }

    pub(super) fn wait_of(
        &self,
        pid: u32,
        session: u64,
    ) -> Result<Option<(ByteClaim, u64)>, String> {
        let state = self.state.lock();
        let _metadata = self.wait_metadata()?;
        let found = state
            .relation_identities
            .connection()
            .query_row(
                "SELECT id,address,write_access,identity,relation_generation
             FROM lock_waits WHERE native_pid=?1 AND session=?2",
                params![pid, session.cast_signed()],
                |row| {
                    let identity: Option<Vec<u8>> = row.get(3)?;
                    let claim = ByteClaim {
                        offset: row.get::<_, i64>(1)?.cast_unsigned(),
                        write: row.get(2)?,
                        row: identity
                            .map(|bytes| {
                                ClaimIdentity::decode(&bytes).ok_or(rusqlite::Error::InvalidQuery)
                            })
                            .transpose()?,
                    };
                    Ok((row.get(0)?, claim, row.get::<_, i64>(4)?.cast_unsigned()))
                },
            )
            .optional()
            .map_err(registry_error)?;
        let Some((id, claim, generation)) = found else {
            return Ok(None);
        };
        if !self.wait_lease_active(&state, pid, session, id)? {
            return Ok(None);
        }
        // A retained relation wait must still name the same identity if its native slot was reused.
        if let Some(slot) = super::super::relation_slot_of_claim(claim.offset) {
            let current: Option<i64> = state
                .relation_identities
                .connection()
                .query_row(
                    "SELECT generation FROM identities WHERE slot=?1",
                    [slot.cast_signed()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(registry_error)?;
            if current != Some(generation.cast_signed()) {
                return Ok(None);
            }
        }
        Ok(Some((claim, generation)))
    }
}
