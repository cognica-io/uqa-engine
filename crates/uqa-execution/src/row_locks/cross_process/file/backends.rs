//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind database backend PIDs to the process attachments and sessions that own native lock claims.

use super::{row_claims::Owner, CoordinatorState, FileLockCoordinator};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use uqa_storage::replication_log::slots::Slot;

fn registry_error(error: rusqlite::Error) -> String {
    format!("access backend lock identities: {error}")
}

pub(super) fn attach(
    connection: &Connection,
    (slot, generation): (u16, u32),
) -> Result<(), String> {
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)
        .map_err(registry_error)?;
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS lock_backends (
            backend_number INTEGER PRIMARY KEY, pid INTEGER NOT NULL UNIQUE, native_pid INTEGER NOT NULL, session INTEGER NOT NULL,
            owner_slot INTEGER NOT NULL, owner_generation INTEGER NOT NULL,
            UNIQUE(native_pid, session)
        );
        CREATE TABLE IF NOT EXISTS lock_prepared_xids (
            xid INTEGER PRIMARY KEY, root INTEGER NOT NULL, native_pid INTEGER NOT NULL, session INTEGER NOT NULL,
            owner_slot INTEGER NOT NULL, owner_generation INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS lock_prepared_session ON lock_prepared_xids(native_pid,session);
        CREATE TABLE IF NOT EXISTS lock_subtransactions (
            child INTEGER PRIMARY KEY, parent INTEGER NOT NULL, root INTEGER NOT NULL,
            backend_number INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS lock_subtransactions_root ON lock_subtransactions(root);
        CREATE INDEX IF NOT EXISTS lock_subtransactions_backend ON lock_subtransactions(backend_number);
        CREATE TABLE IF NOT EXISTS lock_backend_slots (
            backend_number INTEGER PRIMARY KEY, slots BLOB NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS retire_backend_slots AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_slots WHERE backend_number=OLD.backend_number; END;
        CREATE TABLE IF NOT EXISTS lock_backend_origins (
            backend_number INTEGER PRIMARY KEY, origin INTEGER NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS retire_backend_origin AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_origins WHERE backend_number=OLD.backend_number; END;
        CREATE TABLE IF NOT EXISTS lock_backend_xids (
            backend_number INTEGER PRIMARY KEY, xid INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lock_backend_activity (
            backend_number INTEGER PRIMARY KEY, command BLOB NOT NULL, application TEXT NOT NULL,
            wait TEXT, xmin INTEGER, progress BLOB
        );
        CREATE TRIGGER IF NOT EXISTS retire_backend_activity AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_activity WHERE backend_number=OLD.backend_number; END;
        CREATE TRIGGER IF NOT EXISTS retire_backend_xid AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_xids WHERE backend_number=OLD.backend_number; END;
        CREATE TRIGGER IF NOT EXISTS retire_backend_subtransactions AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_subtransactions WHERE backend_number=OLD.backend_number; END",
        )
        .map_err(registry_error)?;
    // A new process can attach while an older backend still owns this coordination database.
    let progress_column: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('lock_backend_activity') WHERE name='progress')",
        [],
        |row| row.get(0),
    ).map_err(registry_error)?;
    if !progress_column {
        transaction
            .execute(
                "ALTER TABLE lock_backend_activity ADD COLUMN progress BLOB",
                [],
            )
            .map_err(registry_error)?;
    }
    // Both the native process ID and a liveness slot can be reused after a crash.
    transaction
        .execute(
            "DELETE FROM lock_prepared_xids WHERE (native_pid=?1 OR owner_slot=?2)
            AND (owner_slot<>?2 OR owner_generation<>?3)",
            params![std::process::id(), slot, generation],
        )
        .map_err(registry_error)?;
    transaction
        .execute(
            "DELETE FROM lock_backends WHERE (native_pid=?1 OR owner_slot=?2)
            AND (owner_slot<>?2 OR owner_generation<>?3)",
            params![std::process::id(), slot, generation],
        )
        .map_err(registry_error)?;
    transaction.commit().map_err(registry_error)
}

struct Backend {
    pid: i32,
    native_pid: u32,
    owner: BackendOwner,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(in crate::row_locks) struct BackendOwner {
    pub(super) process: Owner,
    pub(super) session: u64,
}

impl BackendOwner {
    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            process: Owner {
                slot: row.get("owner_slot")?,
                generation: row.get("owner_generation")?,
            },
            session: row.get::<_, i64>("session")?.cast_unsigned(),
        })
    }
}

pub(super) struct BackendTransaction {
    pub(super) xid: u32,
    pub(super) owner: BackendOwner,
}

impl Backend {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            pid: row.get(0)?,
            native_pid: row.get(1)?,
            owner: BackendOwner::from_row(row)?,
        })
    }
}

impl CoordinatorState {
    fn registered_number(&self, session: u64) -> Result<u32, String> {
        let connection = self.relation_identities.connection();
        let (slot, generation) = self.rows.attachment();
        let number: u32 = connection.query_row(
            "SELECT backend_number FROM lock_backends WHERE native_pid=?1 AND session=?2 AND owner_slot=?3 AND owner_generation=?4",
            params![std::process::id(), session.cast_signed(), slot, generation],
            |row| row.get(0),
        ).map_err(registry_error)?;
        Ok(number)
    }
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn set_temporary_slots(
        &self,
        session: u64,
        slots: &[Slot],
    ) -> Result<(), String> {
        let state = self.state.lock();
        let connection = state.relation_identities.connection();
        let number = state.registered_number(session)?;
        if slots.is_empty() {
            connection.execute(
                "DELETE FROM lock_backend_slots WHERE backend_number=?1",
                [number],
            )
        } else {
            let data = serde_json::to_vec(slots).map_err(|e| e.to_string())?;
            connection.execute(
                "INSERT INTO lock_backend_slots(backend_number,slots) VALUES(?1,?2)
                 ON CONFLICT(backend_number) DO UPDATE SET slots=excluded.slots",
                params![number, data],
            )
        }
        .map_err(registry_error)?;
        Ok(())
    }

    pub(in crate::row_locks) fn temporary_slots(&self) -> Result<Vec<(i32, Slot)>, String> {
        let mut state = self.state.lock();
        let owners =
            {
                let mut query=state.relation_identities.connection().prepare_cached(
                "SELECT b.pid,b.native_pid,b.owner_slot,b.owner_generation,b.session,s.slots
                 FROM lock_backend_slots s JOIN lock_backends b USING (backend_number)"
            ).map_err(registry_error)?;
                let rows = query
                    .query_map([], |row| {
                        Ok((Backend::from_row(row)?, row.get::<_, Vec<u8>>(5)?))
                    })
                    .map_err(registry_error)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(registry_error)?
            };
        let mut slots = Vec::new();
        for (candidate, data) in owners {
            if let Some(owner) = self.live_backend(&mut state, Some(candidate))? {
                let active: Vec<Slot> = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
                slots.extend(active.into_iter().map(|slot| (owner.pid, slot)));
            }
        }
        Ok(slots)
    }

    pub(in crate::row_locks) fn select_origin(
        &self,
        session: u64,
        origin: Option<u16>,
    ) -> Result<(), String> {
        let state = self.state.lock();
        let connection = state.relation_identities.connection();
        let number = state.registered_number(session)?;
        if let Some(id) = origin {
            connection.execute(
                "INSERT INTO lock_backend_origins(backend_number,origin) VALUES(?1,?2)",
                params![number, id],
            )
        } else {
            connection.execute(
                "DELETE FROM lock_backend_origins WHERE backend_number=?1",
                [number],
            )
        }
        .map_err(registry_error)?;
        Ok(())
    }

    pub(in crate::row_locks) fn origin_owner(&self, origin: u16) -> Result<Option<i32>, String> {
        let mut state = self.state.lock();
        let owners = {
            let mut query = state.relation_identities.connection().prepare_cached(
                "SELECT b.pid,b.native_pid,b.owner_slot,b.owner_generation,b.session
                 FROM lock_backend_origins o JOIN lock_backends b USING (backend_number) WHERE o.origin=?1"
            ).map_err(registry_error)?;
            let rows = query
                .query_map([origin], Backend::from_row)
                .map_err(registry_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(registry_error)?
        };
        for candidate in owners {
            if let Some(owner) = self.live_backend(&mut state, Some(candidate))? {
                return Ok(Some(owner.pid));
            }
        }
        Ok(None)
    }

    pub(super) fn register_backend_xid(&self, session: u64, xid: u32) -> Result<(), String> {
        let state = self.state.lock();
        let count = state
            .relation_identities
            .connection()
            .execute(
                "INSERT OR REPLACE INTO lock_backend_xids (backend_number,xid)
             SELECT backend_number,?1 FROM lock_backends WHERE native_pid=?2 AND session=?3",
                params![xid, std::process::id(), session.cast_signed()],
            )
            .map_err(registry_error)?;
        if count == 0 {
            return Err("transaction backend is no longer registered".into());
        }
        Ok(())
    }

    /// A candidate names the backend's most recently assigned top XID. Its native lock establishes whether it is still active.
    pub(super) fn backend_xid_candidates(
        state: &CoordinatorState,
    ) -> Result<Vec<BackendTransaction>, String> {
        let mut statement = state.relation_identities.connection().prepare_cached(
            "SELECT x.xid,b.owner_slot,b.owner_generation,b.session FROM lock_backend_xids x JOIN lock_backends b USING (backend_number)
             UNION ALL SELECT xid,owner_slot,owner_generation,session FROM lock_prepared_xids WHERE xid=root"
        ).map_err(registry_error)?;
        let candidates = statement
            .query_map([], |row| {
                Ok(BackendTransaction {
                    xid: row.get(0)?,
                    owner: BackendOwner::from_row(row)?,
                })
            })
            .map_err(registry_error)?;
        candidates
            .collect::<rusqlite::Result<_>>()
            .map_err(registry_error)
    }

    pub(in crate::row_locks) fn register_subtransaction(
        &self,
        session: u64,
        child: u32,
        parent: u32,
        root: u32,
    ) -> Result<(), String> {
        let state = self.state.lock();
        let count = state
            .relation_identities
            .connection()
            .execute(
                "INSERT INTO lock_subtransactions(child,parent,root,backend_number)
             SELECT ?1,?2,?3,backend_number FROM lock_backends WHERE native_pid=?4 AND session=?5",
                params![
                    child,
                    parent,
                    root,
                    std::process::id(),
                    session.cast_signed()
                ],
            )
            .map_err(registry_error)?;
        if count != 1 {
            return Err("subtransaction backend is no longer registered".into());
        }
        Ok(())
    }

    pub(in crate::row_locks) fn retire_subtransactions(&self, xid: u32) {
        // Backend retirement also deletes its ancestry if this cleanup is interrupted.
        let state = self.state.lock();
        let _ = state.relation_identities.connection().execute(
            "DELETE FROM lock_subtransactions WHERE child=?1 OR root=?1",
            [xid],
        );
    }

    pub(super) fn subtransaction_parent(
        state: &CoordinatorState,
        child: u32,
    ) -> Result<Option<u32>, String> {
        state
            .relation_identities
            .connection()
            .prepare_cached(
                "SELECT parent FROM lock_subtransactions WHERE child=?1
                 UNION ALL SELECT root FROM lock_prepared_xids WHERE xid=?1 AND xid<>root LIMIT 1",
            )
            .and_then(|mut query| query.query_row([child], |row| row.get(0)).optional())
            .map_err(registry_error)
    }

    /// Keep the transaction owner independent of the preparing backend. A
    /// detached owner has no PID or backend number. The native XID claim
    /// authenticates the root, including after an interrupted detach.
    pub(in crate::row_locks) fn register_prepared_xids(
        &self,
        session: u64,
        root: u32,
        xids: impl Iterator<Item = u32>,
    ) -> Result<(), String> {
        let state = self.state.lock();
        let (slot, generation) = state.rows.attachment();
        let transaction = Transaction::new_unchecked(
            state.relation_identities.connection(),
            TransactionBehavior::Immediate,
        )
        .map_err(registry_error)?;
        {
            let mut insert=transaction.prepare_cached(
                "INSERT OR REPLACE INTO lock_prepared_xids (xid,root,native_pid,session,owner_slot,owner_generation)
                 VALUES (?1,?2,?3,?4,?5,?6)").map_err(registry_error)?;
            for xid in xids {
                insert
                    .execute(params![
                        xid,
                        root,
                        std::process::id(),
                        session.cast_signed(),
                        slot,
                        generation
                    ])
                    .map_err(registry_error)?;
            }
        }
        transaction.commit().map_err(registry_error)
    }

    pub(in crate::row_locks) fn retire_prepared_xids(&self, session: u64) {
        // Reattachment also retires registrations left by a crashed owner.
        let state = self.state.lock();
        let _ = state.relation_identities.connection().execute(
            "DELETE FROM lock_prepared_xids WHERE native_pid=?1 AND session=?2",
            params![std::process::id(), session.cast_signed()],
        );
    }

    pub(in crate::row_locks) fn register_backend(
        &self,
        session: u64,
        pid: i32,
    ) -> Result<u32, String> {
        let state = self.state.lock();
        let (slot, generation) = state.rows.attachment();
        state
            .relation_identities
            .connection()
            .query_row(
                "INSERT INTO lock_backends(pid,native_pid,session,owner_slot,owner_generation)
                 VALUES (?1,?2,?3,?4,?5) RETURNING backend_number",
                params![
                    pid,
                    std::process::id(),
                    session.cast_signed(),
                    slot,
                    generation
                ],
                |row| row.get(0),
            )
            .map_err(registry_error)
    }

    pub(in crate::row_locks) fn unregister_backend(&self, session: u64) -> Result<(), String> {
        let state = self.state.lock();
        let (slot, generation) = state.rows.attachment();
        state
            .relation_identities
            .connection()
            .execute(
                "DELETE FROM lock_backends WHERE native_pid=?1 AND session=?2
                 AND owner_slot=?3 AND owner_generation=?4",
                params![std::process::id(), session.cast_signed(), slot, generation],
            )
            .map_err(registry_error)?;
        Ok(())
    }

    fn live_backend(
        &self,
        state: &mut CoordinatorState,
        backend: Option<Backend>,
    ) -> Result<Option<Backend>, String> {
        let Some(backend) = backend else {
            return Ok(None);
        };
        Ok(self
            .backend_attachment_alive(&mut state.rows, backend.owner.process)?
            .then_some(backend))
    }

    pub(super) fn backend_sessions(
        state: &CoordinatorState,
    ) -> Result<std::collections::HashMap<BackendOwner, i32>, String> {
        let mut statement = state
            .relation_identities
            .connection()
            .prepare_cached(
                "SELECT pid,native_pid,session,owner_slot,owner_generation FROM lock_backends",
            )
            .map_err(registry_error)?;
        let backends = statement
            .query_map([], Backend::from_row)
            .map_err(registry_error)?;
        backends
            .map(|backend| backend.map(|b| (b.owner, b.pid)).map_err(registry_error))
            .collect()
    }

    pub(in crate::row_locks) fn blocking_backend_pids(&self, pid: i32) -> Result<Vec<i32>, String> {
        let backend = {
            let mut state = self.state.lock();
            let found = state
                .relation_identities
                .connection()
                .query_row(
                    "SELECT pid,native_pid,session,owner_slot,owner_generation
                     FROM lock_backends WHERE pid=?1",
                    [pid],
                    Backend::from_row,
                )
                .optional()
                .map_err(registry_error)?;
            self.live_backend(&mut state, found)?
        };
        let Some(backend) = backend else {
            return Ok(Vec::new());
        };
        let mut holders =
            self.native_blocking_sessions(backend.native_pid, backend.owner.session)?;
        holders.sort_unstable();
        holders.dedup();
        let mut pids = Vec::new();
        let mut state = self.state.lock();
        for (owner, session) in holders {
            if (owner, session) == (backend.native_pid, backend.owner.session) {
                continue;
            }
            let found = state
                .relation_identities
                .connection()
                .query_row(
                    "SELECT pid,native_pid,session,owner_slot,owner_generation
                     FROM lock_backends WHERE native_pid=?1 AND session=?2
                     UNION ALL SELECT ?3,native_pid,session,owner_slot,owner_generation
                     FROM lock_prepared_xids WHERE native_pid=?1 AND session=?2 AND xid=root",
                    params![
                        owner,
                        session.cast_signed(),
                        crate::row_locks::prepared::BLOCKER_PID
                    ],
                    Backend::from_row,
                )
                .optional()
                .map_err(registry_error)?;
            if let Some(holder) = self.live_backend(&mut state, found)? {
                pids.push(holder.pid);
            }
        }
        Ok(pids)
    }
}
