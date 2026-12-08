//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind database backend PIDs to the process attachments and sessions that own native lock claims.

use super::{CoordinatorState, FileLockCoordinator};
use rusqlite::{params, Connection, OptionalExtension};

fn registry_error(error: rusqlite::Error) -> String {
    format!("access backend lock identities: {error}")
}

pub(super) fn attach(
    connection: &Connection,
    (slot, generation): (u16, u32),
) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS lock_backends (
            backend_number INTEGER PRIMARY KEY, pid INTEGER NOT NULL UNIQUE, native_pid INTEGER NOT NULL, session INTEGER NOT NULL,
            owner_slot INTEGER NOT NULL, owner_generation INTEGER NOT NULL,
            UNIQUE(native_pid, session)
        );
        CREATE TABLE IF NOT EXISTS lock_subtransactions (
            child INTEGER PRIMARY KEY, parent INTEGER NOT NULL, root INTEGER NOT NULL,
            backend_number INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS lock_subtransactions_root ON lock_subtransactions(root);
        CREATE INDEX IF NOT EXISTS lock_subtransactions_backend ON lock_subtransactions(backend_number);
        CREATE TABLE IF NOT EXISTS lock_backend_xids (
            backend_number INTEGER PRIMARY KEY, xid INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lock_backend_activity (
            backend_number INTEGER PRIMARY KEY, command BLOB NOT NULL, application TEXT NOT NULL,
            wait TEXT, xmin INTEGER
        );
        CREATE TRIGGER IF NOT EXISTS retire_backend_activity AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_activity WHERE backend_number=OLD.backend_number; END;
        CREATE TRIGGER IF NOT EXISTS retire_backend_xid AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_backend_xids WHERE backend_number=OLD.backend_number; END;
        CREATE TRIGGER IF NOT EXISTS retire_backend_subtransactions AFTER DELETE ON lock_backends
        BEGIN DELETE FROM lock_subtransactions WHERE backend_number=OLD.backend_number; END",
        )
        .map_err(registry_error)?;
    // Both the native process ID and a liveness slot can be reused after a crash.
    connection
        .execute(
            "DELETE FROM lock_backends WHERE (native_pid=?1 OR owner_slot=?2)
            AND (owner_slot<>?2 OR owner_generation<>?3)",
            params![std::process::id(), slot, generation],
        )
        .map_err(registry_error)?;
    Ok(())
}

struct Backend {
    pid: i32,
    native_pid: u32,
    session: u64,
    slot: u16,
    generation: u32,
}

pub(super) struct BackendTransaction {
    pub(super) xid: u32,
    pub(super) slot: u16,
    pub(super) generation: u32,
    pub(super) session: u64,
}

impl Backend {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            pid: row.get(0)?,
            native_pid: row.get(1)?,
            session: row.get::<_, i64>(2)?.cast_unsigned(),
            slot: row.get(3)?,
            generation: row.get(4)?,
        })
    }
}

impl FileLockCoordinator {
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
            "SELECT x.xid,b.owner_slot,b.owner_generation,b.session FROM lock_backend_xids x JOIN lock_backends b USING (backend_number)"
        ).map_err(registry_error)?;
        let candidates = statement
            .query_map([], |row| {
                Ok(BackendTransaction {
                    xid: row.get(0)?,
                    slot: row.get(1)?,
                    generation: row.get(2)?,
                    session: row.get::<_, i64>(3)?.cast_unsigned(),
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
            .prepare_cached("SELECT parent FROM lock_subtransactions WHERE child=?1")
            .and_then(|mut query| query.query_row([child], |row| row.get(0)).optional())
            .map_err(registry_error)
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
            .backend_attachment_alive(&mut state.rows, backend.slot, backend.generation)?
            .then_some(backend))
    }

    pub(super) fn backend_sessions(
        state: &CoordinatorState,
    ) -> Result<std::collections::HashMap<(u16, u32, u64), i32>, String> {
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
            .map(|backend| {
                let b = backend.map_err(registry_error)?;
                Ok(((b.slot, b.generation, b.session), b.pid))
            })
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
        let mut holders = self.native_blocking_sessions(backend.native_pid, backend.session)?;
        holders.sort_unstable();
        holders.dedup();
        let mut pids = Vec::new();
        let mut state = self.state.lock();
        for (owner, session) in holders {
            if (owner, session) == (backend.native_pid, backend.session) {
                continue;
            }
            let found = state
                .relation_identities
                .connection()
                .query_row(
                    "SELECT pid,native_pid,session,owner_slot,owner_generation
                     FROM lock_backends WHERE native_pid=?1 AND session=?2",
                    params![owner, session.cast_signed()],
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
