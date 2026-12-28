//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-level resource limits, installed before the initial client login.
//! Sessions opened against an active database inherit its established limits.

use super::{
    Engine, ManagedConnection, Path, PersistentStorageProvider, SQLiteCompressionOptions,
    SQLiteError, StorageBackendResult,
};
use std::sync::Arc;
use uqa_sql::{
    semantics::parameters::{
        catalog::{
            find_parameter, DEFAULT_MAX_PREPARED_TRANSACTIONS, MAX_PREPARED_TRANSACTIONS_SETTING,
        },
        value::parse_setting,
    },
    SQLError,
};

#[derive(Default, Clone, Debug)]
pub struct DatabaseStartup {
    pub(crate) packages: crate::extensions::ExtensionRegistry,
    pub(crate) prepared_capacity: Option<usize>,
}

impl DatabaseStartup {
    /// Inspect the registrations pinned to this startup configuration.
    pub fn extensions(&self) -> &crate::extensions::ExtensionRegistry {
        &self.packages
    }

    /// Pin an immutable set of available packages for this database and its sessions.
    #[must_use]
    pub fn with_extensions(mut self, packages: crate::extensions::ExtensionRegistry) -> Self {
        self.packages = packages;
        self
    }

    pub fn open(self, path: &Path) -> Result<Engine, SQLiteError> {
        self.open_with_connection(ManagedConnection::open(path)?)
    }

    pub fn open_encrypted(self, path: &Path, key: &str) -> Result<Engine, SQLiteError> {
        self.open_with_connection(ManagedConnection::open_encrypted(path, key)?)
    }

    pub fn open_compressed(
        self,
        path: &Path,
        compression: SQLiteCompressionOptions,
    ) -> Result<Engine, SQLiteError> {
        self.open_with_connection(ManagedConnection::open_compressed(path, compression)?)
    }

    pub fn open_compressed_encrypted(
        self,
        path: &Path,
        key: &str,
        compression: SQLiteCompressionOptions,
    ) -> Result<Engine, SQLiteError> {
        self.open_with_connection(ManagedConnection::open_compressed_encrypted(
            path,
            key,
            compression,
        )?)
    }

    /// Use a preconfigured `SQLite` connection, including encrypted and compressed containers.
    pub fn open_with_connection(
        self,
        connection: super::ManagedConnection,
    ) -> Result<Engine, super::SQLiteError> {
        self.from_persistent_provider(
            Arc::new(super::SQLiteStorageProvider::new(connection)),
            None,
            &[],
        )
        .map_err(Engine::sqlite_open_error)
    }

    /// Open the `SQLite` format selected by the database header.
    pub fn open_auto(
        self,
        path: &std::path::Path,
        key: Option<&str>,
    ) -> Result<Engine, super::SQLiteError> {
        self.open_with_connection(super::ManagedConnection::open_auto(path, key)?)
    }

    /// Start a session source without an initial client login.
    pub fn client_sessions(
        self,
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
    ) -> StorageBackendResult<super::ClientSessionSource> {
        Engine::open_provider(
            provider,
            resources,
            self,
            super::lifecycle::ClientStartup::SessionSource,
        )
        .map(|engine| super::ClientSessionSource(Arc::new(engine)))
    }

    /// Pair the catalog with the same transaction owner as the supplied backend.
    pub fn from_persistent_backends(
        self,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        backend: Arc<dyn super::PersistentStorageBackend>,
    ) -> StorageBackendResult<Engine> {
        Engine::open_backends(catalog, backend, self)
    }

    /// Set the database's concurrent prepared transaction limit. SQL and client
    /// startup parameters cannot change this server setting.
    pub fn with_max_prepared_transactions(mut self, limit: u32) -> Result<Self, SQLError> {
        let parameter =
            find_parameter(MAX_PREPARED_TRANSACTIONS_SETTING).expect("declared server setting");
        parse_setting(parameter, &limit.to_string())?;
        self.prepared_capacity = Some(limit as usize);
        Ok(self)
    }

    pub fn in_memory(self) -> Result<Engine, SQLError> {
        let engine = Engine::memory_with_packages(self.packages);
        engine.install_transaction_settings(self.prepared_capacity)?;
        Ok(engine)
    }

    pub fn from_persistent_provider(
        self,
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
        parameters: &[(&str, &str)],
    ) -> StorageBackendResult<Engine> {
        Engine::open_provider(
            provider,
            resources,
            self,
            super::lifecycle::ClientStartup::Connect(parameters),
        )
    }
}

impl Engine {
    /// The server settings shared by this database's sessions.
    #[must_use]
    pub fn database_startup(&self) -> DatabaseStartup {
        DatabaseStartup {
            packages: self.extensions.packages.clone(),
            prepared_capacity: self.row_locks.prepared_capacity(),
        }
    }

    pub(crate) fn install_transaction_settings(
        &self,
        requested: Option<usize>,
    ) -> Result<(), SQLError> {
        self.install_recovered_transactions(requested, || super::TupleCreators::read(self))
    }

    pub(crate) fn install_recovered_transactions(
        &self,
        requested: Option<usize>,
        creators: impl FnOnce() -> Result<uqa_execution::row_locks::RecoveredTransactionIDs, SQLError>,
    ) -> Result<(), SQLError> {
        let limit = self.row_locks.start_prepared_transactions(requested)?;
        self.recover_database_transactions(creators)?;
        if limit != DEFAULT_MAX_PREPARED_TRANSACTIONS as usize {
            self.session.parameters.lock().set_startup_setting(
                MAX_PREPARED_TRANSACTIONS_SETTING,
                limit.to_string(),
                crate::session::StartupSource::Server,
            );
        }
        Ok(())
    }
}
