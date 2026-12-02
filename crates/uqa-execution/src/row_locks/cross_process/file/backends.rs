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
            pid INTEGER PRIMARY KEY, native_pid INTEGER NOT NULL, session INTEGER NOT NULL,
            owner_slot INTEGER NOT NULL, owner_generation INTEGER NOT NULL,
            UNIQUE(native_pid, session)
        )",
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
    pub(in crate::row_locks) fn register_backend(
        &self,
        session: u64,
        pid: i32,
    ) -> Result<(), String> {
        let state = self.state.lock();
        let (slot, generation) = state.rows.attachment();
        state
            .relation_identities
            .connection()
            .execute(
                "INSERT INTO lock_backends(pid,native_pid,session,owner_slot,owner_generation)
                 VALUES (?1,?2,?3,?4,?5)",
                params![
                    pid,
                    std::process::id(),
                    session.cast_signed(),
                    slot,
                    generation
                ],
            )
            .map_err(registry_error)?;
        Ok(())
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
        let Some((claim, generation)) = self.wait_of(backend.native_pid, backend.session)? else {
            return Ok(Vec::new());
        };
        let native_pid = std::process::id();
        let mut holders: Vec<_> = self
            .local_holders_conflicting(claim, generation)
            .into_iter()
            .map(|session| (native_pid, session))
            .collect();
        holders.extend(
            self.holder_sessions(claim, generation)?
                .into_iter()
                .map(|h| (h.pid, h.session)),
        );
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
