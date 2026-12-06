//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical connection pooling retains database ownership through final close.

use parking_lot::{Condvar, Mutex};
use rusqlite::Connection;
use std::sync::Arc;

use super::{
    ownership::DatabaseOwner, snapshot::PhysicalConnection, source::DatabaseSource, ConnectionSpec,
    ManagedConnection, Result, SQLiteError,
};

struct PoolState {
    idle: Vec<PhysicalConnection>,
    open: usize,
}

pub(super) struct ConnectionPool {
    pub(super) memory_catalog: Mutex<super::ownership::MemoryCatalogAdmission>,
    pub(super) tuple_headers: Mutex<super::tuple_headers::PhysicalTupleDirectory>,
    pub(super) memory_identity: Mutex<Option<String>>,
    pub(super) serializable_leases: Mutex<Option<Arc<uqa_storage::mvcc::LocalSerializableLeases>>>,
    pub(super) receipt_state: Arc<uqa_storage::mvcc::LocalSerializableState>,
    pub(super) serializable_connection:
        Mutex<Option<(uqa_storage::mvcc::DatabaseId, ManagedConnection)>>,
    pub(super) snapshot_registry: Mutex<
        Option<(
            uqa_storage::mvcc::DatabaseId,
            std::sync::Weak<uqa_storage::mvcc::SnapshotRegistry>,
        )>,
    >,
    pub(super) metadata_snapshot_registry: Mutex<
        Option<(
            uqa_storage::mvcc::DatabaseId,
            std::sync::Weak<uqa_storage::mvcc::SnapshotRegistry<uqa_storage::mvcc::MetadataEpoch>>,
        )>,
    >,
    pub(super) spec: ConnectionSpec,
    pub(super) auxiliary_key: Option<uqa_storage::StorageEncryptionKey>,
    max_connections: usize,
    state: Mutex<PoolState>,
    available: Condvar,
    /// Stable, never-mutating connection used for `PRAGMA data_version`.
    /// Every logical session over this pool must compare versions on this
    /// same connection, and encrypted databases must not repeat key
    /// derivation merely to create a request-local change monitor.
    pub(super) data_version_monitor: Mutex<Option<Connection>>,
    source: Option<Arc<DatabaseSource>>,
    // Keep restoration excluded until every physical connection has closed.
    pub(super) owner: Option<Arc<DatabaseOwner>>,
    /// Decoded document columns shared by every session of this database.
    pub(super) decoded_columns: crate::document_store::decoded_columns::DecodedColumns,
    /// Weak graph slots do not keep graph payloads or invoking session allowances alive.
    pub(super) hnsw_graphs: crate::vector_index::HNSWGraphRegistry,
    // Declared last: callback context outlives every physical connection.
    #[cfg(not(target_os = "emscripten"))]
    pub(super) checkpoint: Option<super::checkpoint::Checkpoint>,
}

impl ConnectionPool {
    pub(super) fn new(
        mut spec: ConnectionSpec,
        initial: Connection,
        max_connections: usize,
        owner: Option<Arc<DatabaseOwner>>,
    ) -> Result<Arc<Self>> {
        let source = DatabaseSource::capture(&mut spec, &initial)?.map(Arc::new);
        let auxiliary_key = match &spec {
            #[cfg(not(target_os = "emscripten"))]
            ConnectionSpec::File {
                path,
                key: Some(key),
            } if source.is_some() => Some(key.auxiliary_key(&initial, path, owner.as_ref())?),
            ConnectionSpec::File { key: Some(key), .. } => Some(key.supplied.clone()),
            #[cfg(not(target_os = "emscripten"))]
            ConnectionSpec::Compressed {
                path,
                key: Some(key),
                ..
            } => {
                let uqa_storage::PersistentStorageIdentity::File(path) =
                    uqa_storage::PersistentStorageIdentity::for_database_path(path)?
                else {
                    unreachable!("compressed database file")
                };
                Some(super::encryption::DatabaseKeys::credential(
                    crate::compressed_vfs::auxiliary_root(&initial)?,
                    &path,
                    key,
                    owner.as_ref(),
                ))
            }
            #[cfg(target_os = "emscripten")]
            ConnectionSpec::Compressed { key, .. } => key.clone(),
            ConnectionSpec::Auxiliary { key, .. } => key.as_ref().map(|key| key.supplied.clone()),
            _ => None,
        };
        #[cfg(not(target_os = "emscripten"))]
        let checkpoint =
            super::checkpoint::Checkpoint::start(&spec, source.clone(), owner.clone())?;
        // The stable SQLite monitor pins the original file identity even if all
        // checkout connections are discarded. A separate Unix File must not be
        // opened and closed here: close can release other SQLite POSIX locks.
        let (idle, monitor) = if source.is_some() {
            (Vec::new(), Some(initial))
        } else {
            (vec![PhysicalConnection::new(initial)], None)
        };
        Ok(Arc::new(Self {
            memory_catalog: Mutex::default(),
            tuple_headers: Mutex::default(),
            memory_identity: Mutex::new(None),
            serializable_leases: Mutex::new(None),
            receipt_state: Arc::default(),
            serializable_connection: Mutex::new(None),
            snapshot_registry: Mutex::new(None),
            metadata_snapshot_registry: Mutex::new(None),
            #[cfg(not(target_os = "emscripten"))]
            checkpoint,
            spec,
            auxiliary_key,
            max_connections: max_connections.max(1),
            state: Mutex::new(PoolState {
                open: idle.len(),
                idle,
            }),
            available: Condvar::new(),
            data_version_monitor: Mutex::new(monitor),
            source,
            owner,
            decoded_columns: crate::document_store::decoded_columns::DecodedColumns::new(
                crate::document_store::decoded_columns::DEFAULT_LIMIT,
            ),
            hnsw_graphs: crate::vector_index::HNSWGraphRegistry::default(),
        }))
    }

    pub(super) fn check_source(&self) -> Result<()> {
        self.source.as_ref().map_or(Ok(()), |source| source.check())
    }

    pub(super) fn open_connection(&self) -> Result<Connection> {
        self.check_source()?;
        let connection = self.spec.open(super::ConnectionOpen::Pooled);
        self.check_source()?;
        let connection = connection?;
        if let Some(source) = &self.source {
            source.check_connection(&connection)?;
        }
        #[cfg(not(target_os = "emscripten"))]
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint.install(&connection);
        }
        Ok(connection)
    }

    pub(super) fn checkout(self: &Arc<Self>) -> Result<PooledConnection> {
        self.checkout_with_cancellation(None)
    }

    pub(super) fn checkout_with_cancellation(
        self: &Arc<Self>,
        cancellation: Option<&uqa_core::CancellationToken>,
    ) -> Result<PooledConnection> {
        loop {
            if let Some(cancellation) = cancellation {
                cancellation.check()?;
            }
            self.check_source()?;
            let mut state = self.state.lock();
            if let Some(connection) = state.idle.pop() {
                return Ok(PooledConnection {
                    pool: Arc::clone(self),
                    connection: Some(connection),
                    physical_catalog: None,
                });
            }
            if state.open < self.max_connections {
                state.open += 1;
                drop(state);
                return match self.open_connection() {
                    Ok(connection) => Ok(PooledConnection {
                        pool: Arc::clone(self),
                        connection: Some(PhysicalConnection::new(connection)),
                        physical_catalog: None,
                    }),
                    Err(error) => {
                        let mut state = self.state.lock();
                        state.open -= 1;
                        self.available.notify_one();
                        Err(error)
                    }
                };
            }
            if cancellation.is_some() {
                self.available
                    .wait_for(&mut state, std::time::Duration::from_millis(10));
            } else {
                self.available.wait(&mut state);
            }
        }
    }

    fn checkin(&self, connection: PhysicalConnection) {
        self.state.lock().idle.push(connection);
        self.available.notify_one();
    }

    fn discard(&self) {
        let mut state = self.state.lock();
        state.open -= 1;
        self.available.notify_one();
    }
}

pub(crate) struct PooledConnection {
    pool: Arc<ConnectionPool>,
    connection: Option<PhysicalConnection>,
    pub(super) physical_catalog: Option<super::ownership::PhysicalCatalogLease>,
}

impl PooledConnection {
    pub(crate) fn connection(&self) -> Result<&Connection> {
        self.connection
            .as_ref()
            .map(|physical| &physical.connection)
            .ok_or(SQLiteError::MissingCheckedOutConnection)
    }

    pub(super) fn physical(&self) -> Result<&PhysicalConnection> {
        self.connection
            .as_ref()
            .ok_or(SQLiteError::MissingCheckedOutConnection)
    }

    pub(super) fn physical_mut(&mut self) -> Result<&mut PhysicalConnection> {
        self.connection
            .as_mut()
            .ok_or(SQLiteError::MissingCheckedOutConnection)
    }

    pub(crate) fn connection_mut(&mut self) -> Result<&mut Connection> {
        self.physical_mut().map(|physical| &mut physical.connection)
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        let reusable = connection.connection.is_autocommit()
            || connection.connection.execute_batch("ROLLBACK").is_ok();
        if reusable {
            self.pool.checkin(connection);
        } else {
            self.pool.discard();
        }
    }
}

impl Drop for ConnectionPool {
    fn drop(&mut self) {
        #[cfg(not(target_os = "emscripten"))]
        if let Some(checkpoint) = &mut self.checkpoint {
            checkpoint.stop();
        }
    }
}
