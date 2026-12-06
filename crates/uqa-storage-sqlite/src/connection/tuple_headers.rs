//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical SQL writers hold `SQLite`'s main-file reservation until transaction completion. Their tuple headers use a separate database so publishing a lock never commits or rolls back the row transaction.

use super::{ManagedConnection, Result, SQLiteError};
use crate::mvcc::RecordBinding;
use rusqlite::{Connection, OptionalExtension};
use std::sync::Arc;
use uqa_storage::{
    encryption_key::AuxiliaryFile,
    mvcc::{DatabaseId, VersionError, VersionedKeyValueStore, VersionedSessionOptions},
    read_control::StorageReadControl,
    StorageBackendResult,
};

const OWNER_KEY: &str = "sqlite_physical_tuple_directory";

#[derive(Default)]
pub(super) struct PhysicalTupleDirectory {
    memory_owner: Option<DatabaseId>,
    store: Option<(DatabaseId, Arc<VersionedKeyValueStore>)>,
}

impl ManagedConnection {
    pub(crate) fn tuple_directory_owner(connection: &Connection) -> Result<Option<DatabaseId>> {
        let id = connection
            .prepare_cached("SELECT unhex(value) FROM _metadata WHERE key = ?1")?
            .query_row([OWNER_KEY], |row| row.get::<_, [u8; 16]>(0))
            .optional()?;
        Ok(id.map(DatabaseId::from_bytes))
    }

    pub(crate) fn prepare_physical_catalog(
        &self,
        connection: &Connection,
        control: &StorageReadControl,
    ) -> Result<Option<DatabaseId>> {
        if let Some(owner) = Self::tuple_directory_owner(connection)? {
            return Ok(Some(owner));
        }
        // A fresh native restore publishes its catalog and records in one transaction.
        if self.session.native_restore.lock().is_some() {
            return Ok(None);
        }
        self.create_tuple_directory(connection, control).map(Some)
    }

    fn create_tuple_directory(
        &self,
        connection: &Connection,
        control: &StorageReadControl,
    ) -> Result<DatabaseId> {
        let owner: [u8; 16] = connection.query_row(
            "INSERT INTO _metadata (key, value) VALUES (?1, hex(randomblob(16))) RETURNING unhex(value)",
            [OWNER_KEY], |row| row.get(0),
        )?;
        let owner = DatabaseId::from_bytes(owner);
        self.physical_tuple_directory(RecordBinding::Create(owner), control)?;
        Ok(owner)
    }

    pub(crate) fn forget_tuple_directory_owner(connection: &Connection) -> Result<()> {
        connection.execute("DELETE FROM _metadata WHERE key = ?1", [OWNER_KEY])?;
        Ok(())
    }

    pub(crate) fn remember_memory_tuple_directory(&self, id: DatabaseId) {
        if self.database_path().is_none() {
            self.pool.tuple_headers.lock().memory_owner = Some(id);
        }
    }

    pub(crate) fn native_tuple_directory_committed(&self) {
        *self.pool.tuple_headers.lock() = PhysicalTupleDirectory::default();
    }

    pub(crate) fn physical_tuple_directory(
        &self,
        binding: RecordBinding,
        control: &StorageReadControl,
    ) -> Result<Arc<VersionedKeyValueStore>> {
        self.pool.check_source()?;
        let owner = binding.identity();
        let mut directory = loop {
            control.check()?;
            if let Some(held) = self
                .pool
                .tuple_headers
                .try_lock_for(std::time::Duration::from_millis(2))
            {
                break held;
            }
        };
        if let Some((id, store)) = &directory.store {
            if *id == owner {
                return Ok(store.clone());
            }
        }
        let connection = if let Some(path) = self.database_path() {
            let uqa_storage::PersistentStorageIdentity::File(path) =
                uqa_storage::PersistentStorageIdentity::for_database_path(path)?
            else {
                unreachable!("file-backed SQLite catalog")
            };
            let file = AuxiliaryFile::TupleHeaders(owner);
            let path = file.path(&path);
            if matches!(binding, RecordBinding::Open(_)) && !path.try_exists()? {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "physical tuple directory is missing",
                )
                .into());
            }
            let key = self
                .auxiliary_encryption_key()
                .map(|key| key.for_file(file, &path))
                .transpose()?;
            Self::open_auxiliary(&path, key)?
        } else if matches!(binding, RecordBinding::Create(_)) {
            Self::open_in_memory()?
        } else {
            return Err(VersionError::WrongDatabase.into());
        };
        let records = crate::SQLiteRecordStore::open_unmapped(&connection, Some(binding), control)?;
        let store = Arc::new(VersionedKeyValueStore::new(
            Arc::new(records),
            None,
            VersionedSessionOptions::default(),
        ));
        directory.store = Some((owner, Arc::clone(&store)));
        Ok(store)
    }

    pub(super) fn with_tuple_header_store<R>(
        &self,
        control: &StorageReadControl,
        operation: impl FnOnce(&VersionedKeyValueStore) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<R> {
        self.visit_tuple_header_store(control, true, |store| {
            operation(store.ok_or(SQLiteError::SessionMappingMismatch)?)
        })
    }

    pub(crate) fn retained_tuple_mark_end(
        &self,
        table: uqa_storage::document_store::identifiers::DocumentIdNamespace,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<Option<uqa_core::TupleLocation>> {
        let session_control;
        let control = if let Some(control) = control {
            control
        } else {
            session_control = StorageReadControl::new(
                &uqa_core::memory::MemoryBudget::new(
                    VersionedSessionOptions::default().retained_bytes,
                ),
                &self.session.write_cancellation,
            );
            &session_control
        };
        self.visit_tuple_header_store(control, false, |store| {
            let Some(store) = store else { return Ok(None) };
            // Native record sessions reserve their tuple blocks through their durable identifier allocator.
            if self.session.logical.get().is_some() {
                return Ok(None);
            }
            store
                .record_snapshot()
                .and_then(|view| {
                    uqa_storage::key_value::KeyValueTupleMarkRecords::last_location(
                        &view, table, control,
                    )
                })
                .map_err(VersionError::into_storage_error)
        })
    }

    fn visit_tuple_header_store<R>(
        &self,
        control: &StorageReadControl,
        initialize_during_restore: bool,
        operation: impl FnOnce(Option<&VersionedKeyValueStore>) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<R> {
        control.check()?;
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        if let Some(logical) = self.session.logical.get() {
            return operation(Some(logical));
        }
        // BEGIN retains the catalog format until its pinned physical connection is returned.
        let active = self.session.transaction.lock().is_some();
        let _catalog = (!active)
            .then(|| self.retain_physical_catalog(Some(control)))
            .transpose()?;
        if let Some(error) = self.session.transaction_failure.lock().as_ref() {
            return Err(SQLiteError::TransactionAborted(error.clone()).into());
        }
        let memory_owner = self.pool.tuple_headers.lock().memory_owner;
        let owner = if memory_owner.is_some() {
            memory_owner
        } else {
            self.with_native(|sqlite| match Self::tuple_directory_owner(sqlite)? {
                Some(owner) => Ok(Some(owner)),
                None if self.session.native_restore.lock().is_some() => initialize_during_restore
                    .then(|| self.create_tuple_directory(sqlite, control))
                    .transpose(),
                None => Err(SQLiteError::SessionMappingMismatch),
            })?
        };
        let Some(owner) = owner else {
            return operation(None);
        };
        let store = self.physical_tuple_directory(RecordBinding::Open(owner), control)?;
        let session = store.new_controlled_session(&StorageReadControl::new(
            control.memory(),
            &self.session.write_cancellation,
        ));
        operation(Some(&session))
    }
}
