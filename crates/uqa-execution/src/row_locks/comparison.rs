//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live equivalence classes of index keys. The transient lock registry is shared by
//! durable database clients. A memory database uses the same schema in memory.
//!
//! Each sample contains exactly one key. No statement or guard survives the call
//! to the comparator. Increasing generations make an append after the last
//! observed key conditional on the absence of a newer representative.

use super::{Arc, KeyReservationIdentity, Mutex, RowLockManager};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use uqa_core::{
    memory::BudgetedVec,
    value_image::{decode_value_image, ValueImageError, ValueImageReader},
    Value,
};
use uqa_sql::SQLError;
use uqa_storage::read_control::StorageReadControl;

pub(super) type Group = [u8; 16];
pub(super) type Owner = (u16, u32);

pub(super) enum Directory {
    Local(Mutex<Option<Connection>>),
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    Shared(Arc<super::FileLockCoordinator>),
}

pub(super) struct Lease {
    directory: Arc<Directory>,
    pin: i64,
}

fn error(error: rusqlite::Error) -> SQLError {
    SQLError::Internal(format!("comparison key reservation: {error}"))
}

pub(super) fn initialize(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS comparison_keys (
           generation INTEGER PRIMARY KEY AUTOINCREMENT, index_id BLOB NOT NULL, image BLOB NOT NULL
         );
         CREATE INDEX IF NOT EXISTS comparison_index_keys ON comparison_keys(index_id,generation);
         CREATE TABLE IF NOT EXISTS comparison_pins (
           pin INTEGER PRIMARY KEY, generation INTEGER NOT NULL, owner_slot INTEGER, owner_generation INTEGER
         );
         CREATE INDEX IF NOT EXISTS comparison_holders ON comparison_pins(generation);
         CREATE INDEX IF NOT EXISTS comparison_owners ON comparison_pins(owner_slot,owner_generation);
         CREATE TRIGGER IF NOT EXISTS retire_comparison_key AFTER DELETE ON comparison_pins
         WHEN NOT EXISTS(SELECT 1 FROM comparison_pins WHERE generation=OLD.generation)
         BEGIN DELETE FROM comparison_keys WHERE generation=OLD.generation; END;"
    )
}

type KeyResult<T> = Result<T, SQLError>;

impl Directory {
    fn access<T>(
        &self,
        action: impl FnOnce(&Connection, Option<Owner>) -> KeyResult<T>,
    ) -> KeyResult<T> {
        match self {
            Self::Local(database) => {
                let mut database = database.lock();
                let connection = match database.as_ref() {
                    Some(connection) => connection,
                    None => {
                        let connection = Connection::open_in_memory().map_err(error)?;
                        initialize(&connection).map_err(error)?;
                        database.insert(connection)
                    }
                };
                action(connection, None)
            }
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            Self::Shared(coordinator) => coordinator.comparison_keys(action),
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The native row grant has already been released. A stale pin can only
        // retain a representative, never a grant.
        let _ = self.directory.access(|connection, _| {
            connection
                .execute("DELETE FROM comparison_pins WHERE pin=?1", [self.pin])
                .map_err(error)
        });
    }
}

enum Step {
    Compare(i64, BudgetedVec<u8>),
    Pinned { generation: i64, pin: i64 },
}

struct Request<'a> {
    group: Group,
    encoded: BudgetedVec<u8>,
    control: &'a StorageReadControl,
}

impl Request<'_> {
    fn step(
        &self,
        connection: &Connection,
        owner: Option<Owner>,
        after: i64,
        equal: bool,
    ) -> KeyResult<Step> {
        let transaction = connection.unchecked_transaction().map_err(error)?;
        // If the sampled class retired while the comparison ran, resume past
        // that generation. A replacement always gets a greater generation.
        let live = equal && transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM comparison_keys WHERE generation=?1 AND index_id=?2)",
            params![after, self.group.as_slice()],
            |row| row.get::<_,bool>(0),
        ).map_err(error)?;
        let generation = if live {
            after
        } else {
            let mut select = transaction
                .prepare_cached(
                    "SELECT generation, image FROM comparison_keys
                 WHERE index_id=?1 AND generation>?2 ORDER BY generation LIMIT 1",
                )
                .map_err(error)?;
            let mut rows = select
                .query(params![self.group.as_slice(), after])
                .map_err(error)?;
            if let Some(row) = rows.next().map_err(error)? {
                let mut image = BudgetedVec::new(self.control.memory());
                let data = row
                    .get_ref(1)
                    .map_err(error)?
                    .as_blob()
                    .map_err(|err| SQLError::Internal(err.to_string()))?;
                image.extend_from_slice(data)?;
                return Ok(Step::Compare(row.get(0).map_err(error)?, image));
            }
            transaction
                .execute(
                    "INSERT INTO comparison_keys(index_id,image) VALUES(?1,?2)",
                    params![self.group.as_slice(), &self.encoded[..]],
                )
                .map_err(error)?;
            transaction.last_insert_rowid()
        };
        transaction.execute(
            "INSERT INTO comparison_pins(generation, owner_slot, owner_generation) VALUES(?1, ?2, ?3)",
            params![generation, owner.map(|o| o.0), owner.map(|o| o.1)],
        ).map_err(error)?;
        let pin = transaction.last_insert_rowid();
        transaction.commit().map_err(error)?;
        Ok(Step::Pinned { generation, pin })
    }
}

fn image_error(error: ValueImageError) -> SQLError {
    match error {
        ValueImageError::Memory(error) => error.into(),
        ValueImageError::Cancelled(error) => error.into(),
        error => SQLError::Internal(format!("comparison key image: {error}")),
    }
}

fn image(value: &Value, control: &StorageReadControl) -> KeyResult<BudgetedVec<u8>> {
    let mut reader = ValueImageReader::new(value, control.memory(), control.cancellation());
    let mut buffer = [0; 8 * 1024];
    let mut bytes = BudgetedVec::new(control.memory());
    loop {
        let read = reader.read(&mut buffer).map_err(image_error)?;
        if read == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&buffer[..read])?;
    }
}

impl RowLockManager {
    fn comparison_directory(&self) -> KeyResult<Arc<Directory>> {
        self.coordinator()?;
        Ok(Arc::clone(self.comparison_keys.get_or_init(|| {
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            if let Some(super::CrossAttachment::Active(coordinator)) = &self.cross {
                return Arc::new(Directory::Shared(Arc::clone(coordinator)));
            }
            Arc::new(Directory::Local(Mutex::default()))
        })))
    }

    pub(crate) fn comparison_identity(
        &self,
        group: Group,
        key: &Value,
        control: &StorageReadControl,
        mut equivalent: impl FnMut(&Value) -> KeyResult<bool>,
    ) -> KeyResult<([u8; 32], KeyReservationIdentity)> {
        let directory = self.comparison_directory()?;
        let request = Request {
            group,
            encoded: image(key, control)?,
            control,
        };
        let mut after = 0;
        let mut equal = false;
        loop {
            control.production_control().check()?;
            let step = directory.access(|db, owner| request.step(db, owner, after, equal))?;
            match step {
                Step::Compare(generation, bytes) => {
                    after = generation;
                    let stored =
                        decode_value_image(&bytes, control.memory(), control.cancellation())
                            .map_err(image_error)?;
                    equal = equivalent(&stored)?;
                }
                Step::Pinned { generation, pin } => {
                    let lease = Lease { directory, pin };
                    let mut hash = Sha256::new();
                    hash.update(b"uqa-comparison-reservation");
                    hash.update(group);
                    hash.update(generation.to_be_bytes());
                    let key = hash.finalize().into();
                    let identity = self.retain_key_reservation(key);
                    identity.keep_comparison(lease);
                    return Ok((key, identity));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
