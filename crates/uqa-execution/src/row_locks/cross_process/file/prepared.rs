//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The registry lives for one continuous attachment to the database. It
//! contains only the startup limit and invalidation state. The database's
//! transaction journal is the sole source of owners and held locks.

use super::FileLockCoordinator;
use uqa_sql::SQLError;
use uqa_storage::native_file::{lock_byte, unlock_byte};

// Adjacent to the change preparation byte and below the holder bitmap.
const TRANSITION: u64 = super::super::CHANGE_PREPARATION_BYTE + 1;
const ADMISSION: u64 = TRANSITION + 1;

pub(in crate::row_locks) struct Lease<'a> {
    coordinator: &'a FileLockCoordinator,
    byte: u64,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let _ = unlock_byte(&self.coordinator.file, self.byte);
    }
}

fn error(error: impl std::fmt::Display) -> SQLError {
    SQLError::Internal(format!("prepared transaction directory: {error}"))
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn prepared_limit(&self, proposed: usize) -> Result<usize, SQLError> {
        let state = self.state.lock();
        let connection = state.relation_identities.connection();
        connection.execute(
            "INSERT INTO lock_prepared_directory VALUES (1, ?1, 0, 0) ON CONFLICT(singleton) DO NOTHING",
            [i64::try_from(proposed).map_err(error)?],
        ).map_err(error)?;
        connection
            .query_row("SELECT capacity FROM lock_prepared_directory", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(error)
            .and_then(|limit| usize::try_from(limit).map_err(error))
    }

    // The corresponding process mutex is acquired first. POSIX byte locks
    // alone do not serialize different threads of one process.
    fn prepared_lease(&self, byte: u64) -> Result<Lease<'_>, SQLError> {
        lock_byte(&self.file, byte, true).map_err(error)?;
        Ok(Lease {
            coordinator: self,
            byte,
        })
    }

    pub(in crate::row_locks) fn prepared_transition(&self) -> Result<Lease<'_>, SQLError> {
        self.prepared_lease(TRANSITION)
    }

    pub(in crate::row_locks) fn prepared_admission(&self) -> Result<Lease<'_>, SQLError> {
        self.prepared_lease(ADMISSION)
    }
}

impl Lease<'_> {
    pub(in crate::row_locks) fn revision(&self) -> Result<Option<i64>, SQLError> {
        let state = self.coordinator.state.lock();
        state
            .relation_identities
            .connection()
            .prepare_cached(
                "SELECT CASE WHEN NOT resolving THEN revision END FROM lock_prepared_directory",
            )
            .and_then(|mut stmt| stmt.query_row([], |row| row.get(0)))
            .map_err(error)
    }

    pub(in crate::row_locks) fn invalidate(&self, resolving: bool) -> Result<(), SQLError> {
        let state = self.coordinator.state.lock();
        state
            .relation_identities
            .connection()
            .execute(
                "UPDATE lock_prepared_directory SET revision=revision+1, resolving=?1",
                [resolving],
            )
            .map_err(error)?;
        Ok(())
    }
}
