//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A session's wait descriptor is indexed in the database's transient registry. Its native lease lasts only for the actual wait, including when the process exits during a wait.

use super::super::{ByteClaim, ClaimIdentity, PROCESS_LIVENESS_BASE};
use super::{lock_would_block, CoordinatorState, FileLockCoordinator, SLOT_METADATA_LOCK_BYTE};
use rusqlite::{params, Connection, Params};

mod queue;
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
            relation_generation INTEGER NOT NULL, started INTEGER NOT NULL, queue_position INTEGER NOT NULL DEFAULT 0,
            UNIQUE(native_pid,session)
         );
         CREATE INDEX IF NOT EXISTS lock_waits_by_relation ON lock_waits(relation_generation,queue_position,id);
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
pub(super) struct Metadata<'a>(&'a std::fs::File);

impl Drop for Metadata<'_> {
    fn drop(&mut self) {
        let _ = unlock_byte(self.0, SLOT_METADATA_LOCK_BYTE);
    }
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn waiting_for_relation(&self, session: u64, relation: &[u8]) -> bool {
        let state = self.state.lock();
        state
            .waits
            .get(&session)
            .and_then(|wait| super::super::requested_relation(wait.claim.offset))
            .is_some_and(|(slot, _)| state.relation_identities.pinned_slot(relation) == Some(slot))
    }

    #[cfg(test)]
    pub(in crate::row_locks) fn has_local_waits(&self) -> bool {
        !self.state.lock().waits.is_empty()
    }

    pub(super) fn wait_metadata(&self) -> Result<Metadata<'_>, String> {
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
        let started = active
            .filter(|w| {
                w.claim.row == claim.row
                    && w.claim.offset == claim.offset
                    && w.generation == generation
            })
            .map_or_else(uqa_core::clock_timestamp_micros, |w| w.started);
        let already_waiting = active.is_some();
        let _metadata = self.wait_metadata()?;
        self.publish_pending_holders(&mut state);
        let (slot, owner_generation) = state.rows.attachment();
        let transaction = state
            .relation_identities
            .connection()
            .unchecked_transaction()
            .map_err(registry_error)?;
        let id: i64 = transaction.query_row(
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
        if let Some((slot, mode)) = super::super::requested_relation(claim.offset) {
            self.place_relation_wait(&state, session, id, slot, mode, generation)?;
        }
        transaction.commit().map_err(registry_error)?;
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
        if !state.waits.contains_key(&session) {
            return Ok(());
        }
        let _metadata = self.wait_metadata()?;
        self.retire_wait(&mut state, session)
    }

    /// The caller holds the metadata byte. Retiring a deadlock victim under the graph lock leaves exactly one failed waiter for a simple cycle.
    fn retire_wait(&self, state: &mut CoordinatorState, session: u64) -> Result<(), String> {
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

    /// Read through the same registry and native lease for single-session observations and complete queue snapshots. The caller holds the metadata byte.
    fn live_waits(
        &self,
        state: &CoordinatorState,
        sql: &str,
        params: impl Params,
    ) -> Result<Vec<WaitRecord>, String> {
        let mut stmt = state
            .relation_identities
            .connection()
            .prepare_cached(sql)
            .map_err(registry_error)?;
        let rows = stmt
            .query_map(params, WaitRecord::from_row)
            .map_err(registry_error)?;
        let mut waits = Vec::new();
        for row in rows {
            let w = row.map_err(registry_error)?;
            if self.wait_lease_active(state, w.pid, w.session, w.id)?
                && Self::observed_relation_generation(state, w.claim.offset)? == Some(w.generation)
            {
                waits.push(w);
            }
        }
        Ok(waits)
    }

    pub(super) fn observed_waits(
        &self,
        state: &CoordinatorState,
    ) -> Result<Vec<ObservedWait>, String> {
        let waits = self.live_waits(state, "SELECT * FROM lock_waits ORDER BY id", [])?;
        Ok(waits
            .into_iter()
            .filter_map(|wait| {
                let target = if let Some(ClaimIdentity::Transaction(
                    crate::row_locks::TransactionLockId::Assigned(xid),
                )) = wait.claim.row
                {
                    WaitTarget::Transaction(xid)
                } else {
                    let (_, mode) = super::super::requested_relation(wait.claim.offset)?;
                    WaitTarget::Relation {
                        generation: wait.generation,
                        mode,
                    }
                };
                Some(ObservedWait {
                    owner: super::BackendOwner {
                        process: super::row_claims::Owner {
                            slot: wait.slot,
                            generation: wait.owner_generation,
                        },
                        session: wait.session,
                    },
                    target,
                    started: wait.started,
                })
            })
            .collect())
    }

    #[cfg(test)]
    pub(super) fn wait_of(
        &self,
        pid: u32,
        session: u64,
    ) -> Result<Option<(ByteClaim, u64)>, String> {
        let state = self.state.lock();
        let _metadata = self.wait_metadata()?;
        Ok(self
            .session_wait(&state, pid, session)?
            .map(|w| (w.claim, w.generation)))
    }

    #[cfg(test)]
    fn session_wait(
        &self,
        state: &CoordinatorState,
        pid: u32,
        session: u64,
    ) -> Result<Option<WaitRecord>, String> {
        Ok(self
            .live_waits(
                state,
                "SELECT * FROM lock_waits WHERE native_pid=?1 AND session=?2",
                params![pid, session.cast_signed()],
            )?
            .pop())
    }
}

pub(super) enum WaitTarget {
    Transaction(u32),
    Relation {
        generation: u64,
        mode: crate::row_locks::RelationLockMode,
    },
}

pub(super) struct ObservedWait {
    pub(super) owner: super::BackendOwner,
    pub(super) target: WaitTarget,
    pub(super) started: i64,
}

struct WaitRecord {
    slot: u16,
    owner_generation: u32,
    started: i64,
    id: i64,
    pid: u32,
    session: u64,
    claim: ByteClaim,
    generation: u64,
}

impl WaitRecord {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let identity: Option<Vec<u8>> = row.get("identity")?;
        let claim = ByteClaim {
            offset: row.get::<_, i64>("address")?.cast_unsigned(),
            write: row.get("write_access")?,
            row: identity
                .map(|bytes| ClaimIdentity::decode(&bytes).ok_or(rusqlite::Error::InvalidQuery))
                .transpose()?,
        };
        Ok(Self {
            id: row.get("id")?,
            slot: row.get("owner_slot")?,
            owner_generation: row.get("owner_generation")?,
            started: row.get("started")?,
            pid: row.get("native_pid")?,
            session: row.get::<_, i64>("session")?.cast_unsigned(),
            claim,
            generation: row.get::<_, i64>("relation_generation")?.cast_unsigned(),
        })
    }
}
