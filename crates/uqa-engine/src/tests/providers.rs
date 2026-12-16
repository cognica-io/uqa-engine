//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Explicit provider identities for native API and lifecycle qualification.

use crate::Engine;
use std::{path::Path, sync::Arc};

/// The source position a backup can capture, independent of the host's live position file.
pub(crate) fn stored_sequence_position(engine: &Engine, name: &str) -> (i64, bool, i64) {
    if !engine.is_persistent() {
        let state = engine.sequence_state(name).unwrap().unwrap().1;
        return (state.current, state.called, state.log_count);
    }
    let relation = uqa_core::RelationIdentity::new("public", name);
    let row = engine
        .new_session()
        .unwrap()
        .storage
        .catalog
        .as_ref()
        .unwrap()
        .load_sequence_rows()
        .unwrap()
        .into_iter()
        .find(|row| row.relation == relation)
        .unwrap();
    (row.current, row.called, row.log_count)
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Provider {
    Memory,
    SQLiteNative,
    SQLiteKeyValue,
    Redb,
}

impl Provider {
    pub(crate) fn open_with_retention(self, path: &Path, retained_bytes: usize) -> Engine {
        let options = uqa_storage::mvcc::VersionedSessionOptions { retained_bytes };
        match self {
            Self::Memory => Engine::in_memory_with_retention(uqa_core::memory::MemoryBudget::new(
                retained_bytes,
            )),
            Self::SQLiteNative => native_with_retention(
                uqa_storage_sqlite::ManagedConnection::open(path).unwrap(),
                options,
            ),
            Self::SQLiteKeyValue => Engine::from_persistent_provider(Arc::new(
                uqa_storage_sqlite::SQLiteKeyValueStorage::open_with_options(path, options)
                    .unwrap(),
            ))
            .unwrap(),
            Self::Redb => Engine::from_persistent_provider(Arc::new(
                uqa_storage_redb::RedbStorage::open_with_options(path, options).unwrap(),
            ))
            .unwrap(),
        }
    }

    pub(crate) fn open(self, path: &Path) -> Engine {
        self.open_with_startup(path, crate::DatabaseStartup::default())
    }

    pub(crate) fn open_with_startup(self, path: &Path, startup: crate::DatabaseStartup) -> Engine {
        self.try_with_startup(path, startup).unwrap()
    }

    pub(crate) fn try_with_startup(
        self,
        path: &Path,
        startup: crate::DatabaseStartup,
    ) -> uqa_storage::StorageBackendResult<Engine> {
        let storage: Arc<dyn uqa_storage::PersistentStorageProvider> = match self {
            Self::Memory => {
                return startup.in_memory().map_err(|error| {
                    uqa_storage::StorageBackendError::backend("open memory database", error)
                })
            }
            Self::SQLiteNative => Arc::new(uqa_storage_sqlite::SQLiteStorageProvider::new(
                uqa_storage_sqlite::ManagedConnection::open(path).unwrap(),
            )),
            Self::SQLiteKeyValue => {
                Arc::new(uqa_storage_sqlite::SQLiteKeyValueStorage::open(path).unwrap())
            }
            Self::Redb => Arc::new(uqa_storage_redb::RedbStorage::open(path).unwrap()),
        };
        startup.from_persistent_provider(storage, None, &[])
    }
}

pub(super) fn native_with_retention(
    connection: uqa_storage_sqlite::ManagedConnection,
    options: uqa_storage::mvcc::VersionedSessionOptions,
) -> Engine {
    connection.bind_native_records(options).unwrap();
    Engine::from_persistent_provider(Arc::new(uqa_storage_sqlite::SQLiteStorageProvider::new(
        connection,
    )))
    .unwrap()
}
