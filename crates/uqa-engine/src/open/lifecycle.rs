//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! File-format opening, connection binding, and independent session creation.

use super::{
    Arc, Engine, ManagedConnection, Path, PersistentStorageBackend, PersistentStorageProvider,
    PersistentStorageSession, SQLiteCompressedContainerAnchor, SQLiteCompressionOptions,
    SQLiteError, SQLiteStorageProvider, StorageBackendError, StorageBackendResult,
};
use uqa_storage::catalog::RelationCatalogPositions;

#[derive(Clone)]
pub(super) enum ClientStartup<'a> {
    Connect(&'a [(&'a str, &'a str)], super::DatabaseStartup),
    SessionSource(super::DatabaseStartup),
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    Restore(super::DatabaseStartup),
}

impl ClientStartup<'_> {
    fn settings(&self) -> &super::DatabaseStartup {
        match self {
            Self::Connect(_, startup) | Self::SessionSource(startup) => startup,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            Self::Restore(startup) => startup,
        }
    }
}

impl super::ClientSessionSource {
    /// Open a native `SQLite` database for incoming clients.
    pub fn open(path: &Path) -> Result<Self, SQLiteError> {
        let provider = Arc::new(SQLiteStorageProvider::new(ManagedConnection::open(path)?));
        Self::from_persistent_provider(provider, None).map_err(Engine::sqlite_open_error)
    }

    /// Start database services for a connection manager. Each incoming client runs its own authenticated login.
    pub fn from_persistent_provider(
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
    ) -> StorageBackendResult<Self> {
        super::DatabaseStartup::default().client_sessions(provider, resources)
    }
}

struct BackendSessionProvider {
    backend: Arc<dyn PersistentStorageBackend>,
}

impl PersistentStorageProvider for BackendSessionProvider {
    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        self.backend.open_session_with_cancellation(cancellation)
    }

    fn auxiliary_encryption_key(&self) -> Option<uqa_storage::StorageEncryptionKey> {
        self.backend.auxiliary_encryption_key()
    }

    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        self.backend.open_session()
    }

    fn storage_identity(
        &self,
    ) -> StorageBackendResult<Option<uqa_storage::PersistentStorageIdentity>> {
        self.backend.storage_identity()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// In-memory engine. State lives only as long as this `Engine`.
    pub fn new() -> Self {
        Self::memory_with_packages(crate::extensions::ExtensionRegistry::default())
    }

    pub(super) fn memory_with_packages(packages: crate::extensions::ExtensionRegistry) -> Self {
        Self::new_memory_state(
            uqa_core::memory::MemoryBudget::new(
                uqa_storage::mvcc::VersionedSessionOptions::default().retained_bytes,
            ),
            packages,
        )
    }

    #[cfg(test)]
    pub(crate) fn in_memory_with_retention(memory: uqa_core::memory::MemoryBudget) -> Self {
        Self::new_memory_state(memory, crate::extensions::ExtensionRegistry::default())
    }

    fn new_memory_state(
        memory: uqa_core::memory::MemoryBudget,
        packages: crate::extensions::ExtensionRegistry,
    ) -> Self {
        let storage = super::StorageContext::memory();
        let durable = super::DurableCatalogState::memory(
            storage
                .memory_capture
                .as_ref()
                .expect("memory source domain"),
        )
        .expect("a fresh memory source domain has available registry identities");
        Self::from_memory_state(
            storage,
            durable,
            uqa_execution::catalog::identity::CatalogOidCounter::default(),
            None,
            RelationCatalogPositions::default(),
            memory,
            packages,
        )
    }

    pub(crate) fn from_memory_state(
        storage: super::StorageContext,
        durable: super::DurableCatalogState,
        catalog_oids: uqa_execution::catalog::identity::CatalogOidCounter,
        namespace_end: Option<uqa_core::TupleLocation>,
        relation_ends: RelationCatalogPositions,
        memory: uqa_core::memory::MemoryBudget,
        packages: crate::extensions::ExtensionRegistry,
    ) -> Self {
        let row_locks = Arc::new(crate::row_locks::RowLockManager::with_relation_positions(
            catalog_oids,
            namespace_end,
            relation_ends,
        ));
        let notification_hub = Arc::new(crate::NotificationHub::default());
        let session = Arc::new(super::SessionContext::with_retention(
            super::initial_random_state(),
            memory,
        ));
        let session_id = row_locks
            .register_backend_activity(session.backend_process_id(), &session)
            .expect("new in-memory lock manager");
        let client_level = session.state.client_level();
        let mut runtime = super::QueryRuntime::new(
            super::SQL_FUNCTION_DEPTH_LIMIT,
            client_level,
            session.state.io_timing(),
        );
        runtime.diagnostics.attach_io_backend(
            row_locks
                .active_io()
                .backend(session.backend_process_id())
                .with_reporter(&session),
        );
        session.state.attach_cancellation(&runtime.cancellation);
        let engine = Self {
            storage,
            durable: durable.into_shared(),
            extensions: super::RuntimeExtensions {
                packages,
                ..super::RuntimeExtensions::new(&session, &runtime.statement_gate)
            },
            session,
            epochs: Arc::new(super::EpochCoordinator::new()),
            runtime,
            statistics: crate::statistics::shared_statistics(&row_locks),
            row_locks,
            notification_hub,
            session_id,
            owns_session_registration: true,
            query_table_snapshots: None,
            query_view_snapshots: None,
            query_sql_function_snapshots: None,
            query_catalog_snapshot: None,
            query_transaction_overlay: None,
            query_transaction_origin: None,
        };
        engine.initialize_client_session(crate::ClientConnection::default());
        engine
    }

    pub fn open(path: &Path) -> Result<Self, SQLiteError> {
        let conn = ManagedConnection::open(path)?;
        super::DatabaseStartup::default().open_with_connection(conn)
    }

    /// Classify the on-disk format of `path` without opening it: plain
    /// `SQLite`, UQA compressed container (with its encryption flag), a
    /// missing/empty file, or an unrecognized header (`SQLCipher`
    /// databases fall here because `SQLCipher` encrypts the whole file).
    pub fn detect_database_file(
        path: &Path,
    ) -> std::io::Result<uqa_storage_sqlite::DatabaseFileFormat> {
        uqa_storage_sqlite::detect_database_file_format(path)
    }

    /// Open `path` with the variant its on-disk format calls for.
    ///
    /// - Missing/empty file: creates a new database, `SQLCipher`
    ///   encrypted when `key` is provided, plaintext otherwise.
    /// - Plain `SQLite`: opens plaintext; providing a key is an error
    ///   ([`SQLiteError::NotEncrypted`]) rather than a silent no-op so
    ///   callers never believe an unencrypted database is protected.
    /// - Compressed container: opens with the codec recorded in the
    ///   container header; the encryption flag decides whether `key`
    ///   is required ([`SQLiteError::EncryptionKeyRequired`]) or
    ///   rejected ([`SQLiteError::NotEncrypted`]).
    /// - Unrecognized header: treated as `SQLCipher` when `key` is
    ///   provided; without a key this fails with
    ///   [`SQLiteError::EncryptionKeyRequired`] because an encrypted
    ///   database cannot be told apart from a foreign file.
    ///
    /// New compressed containers are not created through this entry
    /// point; use [`Engine::open_compressed`] or
    /// [`Engine::open_compressed_encrypted`] to choose compression for
    /// a new database.
    pub fn open_auto(path: &Path, key: Option<&str>) -> Result<Self, SQLiteError> {
        super::DatabaseStartup::default().open_auto(path, key)
    }

    /// SQLCipher-backed engine. Applies `key` before any catalog
    /// access, runs migrations, and rebuilds the in-memory table
    /// registry from the encrypted catalog.
    pub fn open_encrypted(path: &Path, key: &str) -> Result<Self, SQLiteError> {
        let conn = ManagedConnection::open_encrypted(path, key)?;
        super::DatabaseStartup::default().open_with_connection(conn)
    }

    /// Compressed SQLite-backed engine. The compression VFS is
    /// schema-neutral: it compresses `SQLite` byte ranges in chunks
    /// without knowledge of UQA catalog tables or columns.
    pub fn open_compressed(
        path: &Path,
        compression: SQLiteCompressionOptions,
    ) -> Result<Self, SQLiteError> {
        let conn = ManagedConnection::open_compressed(path, compression)?;
        super::DatabaseStartup::default().open_with_connection(conn)
    }

    /// Compressed and encrypted SQLite-backed engine. Chunk payloads
    /// are compressed first, then encrypted by the compressed VFS. The v2
    /// format authenticates container metadata, chunk placement, and commit
    /// records, but cannot distinguish replacement by an internally valid
    /// snapshot or fork without an external trusted state anchor.
    /// Security-sensitive deployments that do not require compression should
    /// prefer [`Engine::open_encrypted`] and `SQLCipher`.
    pub fn open_compressed_encrypted(
        path: &Path,
        key: &str,
        compression: SQLiteCompressionOptions,
    ) -> Result<Self, SQLiteError> {
        let conn = ManagedConnection::open_compressed_encrypted(path, key, compression)?;
        super::DatabaseStartup::default().open_with_connection(conn)
    }

    /// Open an encrypted compressed database and reject a different file or
    /// any state other than `trusted_anchor` before `SQLite` reads the main
    /// database. Refresh the trusted anchor after every committed write.
    pub fn open_compressed_encrypted_with_anchor(
        path: &Path,
        key: &str,
        compression: SQLiteCompressionOptions,
        trusted_anchor: SQLiteCompressedContainerAnchor,
    ) -> Result<Self, SQLiteError> {
        let conn = ManagedConnection::open_compressed_encrypted_with_anchor(
            path,
            key,
            compression,
            trusted_anchor,
        )?;
        super::DatabaseStartup::default().open_with_connection(conn)
    }

    /// Authenticate and return the anchor to persist in a trusted store after
    /// committed writes to an encrypted compressed database.
    pub fn compressed_container_anchor(
        path: &Path,
        key: &str,
    ) -> Result<SQLiteCompressedContainerAnchor, SQLiteError> {
        Ok(uqa_storage_sqlite::read_authenticated_anchor(path, key)?)
    }

    /// Create an independent SQL session over this engine's durable database.
    ///
    /// The new session gets its own catalog/backend pair, transaction stack,
    /// runtime variables, prepared statements, statement cache, and
    /// cancellation token. Committed catalog definitions share immutable
    /// allocations; mutations detach the session's copy and synchronize through
    /// shared epochs. Runtime-only Rust extensions are shared. The provider
    /// must return catalog and data handles bound to one session transaction
    /// so every durable mutation commits atomically.
    pub fn new_session(&self) -> StorageBackendResult<Self> {
        let session = self.new_login_session()?;
        session
            .complete_client_login(
                crate::ClientConnection::default(),
                std::iter::empty::<(&str, &str)>(),
            )
            .map_err(|error| StorageBackendError::backend("client login", error))?;
        Ok(session)
    }

    pub(super) fn new_login_session(&self) -> StorageBackendResult<Self> {
        let _statement = self.lock_statement_gate();
        self.new_sibling_session(false, None)
    }

    /// Whether these sessions use the same database identity. This reuses the provider-identified coordinator shared by independent opens and sibling sessions; memory engines have independent identities. Providers without stable storage identity can share only through their retained provider or backend owner.
    #[must_use]
    pub fn shares_database_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.row_locks, &other.row_locks)
    }

    /// Restore an independent internal read view without entering the source statement or acquiring another automatic-maintenance client lease.
    pub(crate) fn new_internal_read_session(&self) -> StorageBackendResult<Self> {
        let mut session = self.new_sibling_session(true, None)?;
        session.runtime.diagnostics = self.runtime.diagnostics.fork();
        Ok(session)
    }

    pub(crate) fn new_internal_retained_read_session(&self) -> StorageBackendResult<Self> {
        let backend = self.storage.backend.as_ref().ok_or_else(|| {
            StorageBackendError::Other("retained reads require persistent storage".into())
        })?;
        let storage_session =
            backend.open_retained_read_session(&uqa_core::CancellationToken::new())?;
        let mut session = self.new_sibling_session(true, Some(storage_session))?;
        session.runtime.diagnostics = self.runtime.diagnostics.fork();
        Ok(session)
    }

    fn new_sibling_session(
        &self,
        internal_read: bool,
        retained_session: Option<PersistentStorageSession>,
    ) -> StorageBackendResult<Self> {
        let provider = self.storage.provider.as_ref().ok_or_else(|| {
            StorageBackendError::Other(
                "independent sessions require a PersistentStorageProvider".into(),
            )
        })?;
        // Only the public factory owns the source statement gate. Internal readers can run on a worker of that statement and must restore their own catalog without borrowing the source transaction or temporary namespace. A retained pair supplies its own fixed catalog view.
        let retained = retained_session.is_some();
        let share_catalog = !internal_read
            && !retained
            && self
                .session
                .transactions
                .try_lock()
                .is_some_and(|stack| stack.is_empty())
            && self.session.state.read().temporary_namespace.is_none();
        if share_catalog {
            self.synchronize_table_catalog()?;
            self.synchronize_table_data()?;
            self.synchronize_catalog_registries()?;
        }
        let observed_epochs = self.epochs.published_epochs();
        let storage_session = match retained_session {
            Some(session) => session,
            None => provider.open_session()?,
        };
        storage_session.validate_transaction_affinity()?;
        let storage_version_before_restore = storage_session.backend.catalog_change_version()?;
        let shared = if share_catalog {
            self.session_from_shared_catalog(&storage_session, provider)?
        } else {
            None
        };
        let mut session = match shared {
            Some(session) => session,
            None => Self::from_initialized_persistent_session(
                storage_session,
                Some(Arc::clone(provider)),
                Some(&self.extensions),
            )?,
        };
        session
            .session
            .statistics_worker
            .store(internal_read, std::sync::atomic::Ordering::Release);
        session.session.notification_subscriptions_required.store(
            self.notification_subscriptions_required(),
            std::sync::atomic::Ordering::Release,
        );
        session.install_database_services(
            Arc::clone(&self.row_locks),
            Arc::clone(&self.notification_hub),
        )?;
        let storage_version_after_restore = session
            .storage
            .backend
            .as_ref()
            .ok_or_else(|| {
                StorageBackendError::Other(
                    "persistent session lost its storage backend during restore".into(),
                )
            })?
            .catalog_change_version()?;
        let epochs =
            Arc::get_mut(&mut session.epochs).expect("new session owns its catalog epoch state");
        if storage_version_before_restore == storage_version_after_restore {
            epochs.share_published_from_at(&self.epochs, observed_epochs);
        } else {
            epochs.share_published_from(&self.epochs);
        }
        // A commit that raced the load advanced a shared publication beyond
        // the generation or storage version captured before the session
        // restored. Only that case needs a second catalog or data refresh.
        // Catalog cells keep independent mutable owners over shared immutable
        // values, so a writer cannot expose uncommitted definitions to siblings.
        if internal_read {
            session.runtime.function_context = Arc::clone(&self.runtime.function_context);
        }
        if !retained {
            session.synchronize_table_catalog()?;
            session.synchronize_table_data()?;
            session.synchronize_catalog_registries()?;
        }
        session.start_automatic_statistics();
        Ok(session)
    }

    /// Build an engine and retain the provider used to create future
    /// independent sessions.
    pub fn from_persistent_provider(
        provider: Arc<dyn PersistentStorageProvider>,
    ) -> StorageBackendResult<Self> {
        Self::from_persistent_provider_with_options(provider, None, &[])
    }

    /// Open a persistent database with installed analyzer resources. Existing descriptors identify dictionaries by their exact digest. Sessions opened from this Engine share the supplied owner.
    pub fn from_persistent_provider_with_analyzer_resources(
        provider: Arc<dyn PersistentStorageProvider>,
        resources: uqa_analysis::AnalyzerResources,
    ) -> StorageBackendResult<Self> {
        Self::from_persistent_provider_with_options(provider, Some(resources), &[])
    }

    /// Open a database with the supplied analyzer resources and client startup parameters. The initial session applies the parameters before its login event.
    pub fn from_persistent_provider_with_options(
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
        parameters: &[(&str, &str)],
    ) -> StorageBackendResult<Self> {
        super::DatabaseStartup::default().from_persistent_provider(provider, resources, parameters)
    }

    pub(super) fn open_provider(
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
        startup: ClientStartup<'_>,
    ) -> StorageBackendResult<Self> {
        let session = provider.open_initial_session()?;
        let mut engine = Self::build_persistent_session(session, Some(provider), true, |engine| {
            engine
                .extensions
                .packages
                .clone_from(&startup.settings().packages);
            engine.extensions.analyzer_resources = resources;
        })?;
        engine.activate_persistent_provider(startup)?;
        Ok(engine)
    }

    pub(super) fn activate_persistent_provider(
        &mut self,
        startup: ClientStartup<'_>,
    ) -> StorageBackendResult<()> {
        let provider = self.storage.provider.as_ref().expect("persistent provider");
        let identity = provider.storage_identity()?;
        let row_locks = crate::row_locks::shared_provider_manager(identity.clone(), provider);
        let notification_hub =
            crate::notifications::shared_provider_notification_hub(identity, provider);
        let requested = startup.settings().prepared_capacity;
        self.install_database_services_with_settings(row_locks, notification_hub, requested)?;
        let connection = crate::ClientConnection::default();
        match startup {
            ClientStartup::SessionSource(_) => {}
            ClientStartup::Connect(parameters, _) => self
                .complete_client_login(connection, parameters.iter().copied())
                .map_err(|error| StorageBackendError::backend("client login", error))?,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            ClientStartup::Restore(_) => self.initialize_client_session(connection),
        }
        self.start_automatic_statistics();
        Ok(())
    }

    /// Build an engine from already-open persistent metadata and data backends. The backend's session factory is retained for independent SQL sessions and latest-committed row-lock rechecks. Prefer [`Self::from_persistent_provider`] when a database-level owner is already available.
    pub fn from_persistent_backends(
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
    ) -> StorageBackendResult<Self> {
        super::DatabaseStartup::default().from_persistent_backends(catalog, backend)
    }

    pub(super) fn open_backends(
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
        settings: super::DatabaseStartup,
    ) -> StorageBackendResult<Self> {
        let identity = backend.storage_identity()?;
        let row_locks = crate::row_locks::shared_backend_manager(identity.clone(), &backend);
        let notification_hub =
            crate::notifications::shared_backend_notification_hub(identity, &backend);
        let provider: Arc<dyn PersistentStorageProvider> = Arc::new(BackendSessionProvider {
            backend: Arc::clone(&backend),
        });
        let mut engine = Self::build_persistent_session(
            PersistentStorageSession::new(catalog, backend),
            Some(provider),
            true,
            |engine| engine.extensions.packages = settings.packages,
        )?;
        engine.install_database_services_with_settings(
            row_locks,
            notification_hub,
            settings.prepared_capacity,
        )?;
        engine
            .complete_client_login(
                crate::ClientConnection::default(),
                std::iter::empty::<(&str, &str)>(),
            )
            .map_err(|error| StorageBackendError::backend("client login", error))?;
        engine.start_automatic_statistics();
        Ok(engine)
    }

    pub(crate) fn install_database_services(
        &mut self,
        locks: Arc<crate::row_locks::RowLockManager>,
        notification_hub: Arc<crate::NotificationHub>,
    ) -> StorageBackendResult<()> {
        self.install_database_services_with_settings(locks, notification_hub, None)
    }

    fn install_database_services_with_settings(
        &mut self,
        locks: Arc<crate::row_locks::RowLockManager>,
        notification_hub: Arc<crate::NotificationHub>,
        requested: Option<usize>,
    ) -> StorageBackendResult<()> {
        let process_id = notification_hub
            .allocate_backend_process_id()
            .map_err(|error| {
                StorageBackendError::Other(format!(
                    "allocate database backend process identifier: {error}"
                ))
            })?;
        self.row_locks
            .unregister_backend_session(self.session_id)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        self.session_id = locks
            .register_backend_activity(
                process_id.unwrap_or_else(|| self.backend_process_id()),
                &self.session,
            )
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        if let Some(process_id) = process_id {
            self.session.install_database_backend_process_id(process_id);
        }
        self.runtime.diagnostics.attach_io_backend(
            locks
                .active_io()
                .backend(self.backend_process_id())
                .with_reporter(&self.session),
        );
        self.statistics = crate::statistics::shared_statistics(&locks);
        self.row_locks = locks;
        self.notification_hub = notification_hub;
        self.install_transaction_settings(requested)
            .map_err(|error| StorageBackendError::backend("database startup", error))
    }

    pub(crate) fn from_initialized_persistent_session(
        storage_session: PersistentStorageSession,
        provider: Option<Arc<dyn PersistentStorageProvider>>,
        extensions: Option<&crate::RuntimeExtensions>,
    ) -> StorageBackendResult<Self> {
        Self::build_persistent_session(storage_session, provider, false, |session| {
            if let Some(extensions) = extensions {
                session.share_runtime_extensions(extensions);
            }
        })
    }

    pub(crate) fn from_maintenance_session(
        storage_session: PersistentStorageSession,
        provider: Arc<dyn PersistentStorageProvider>,
        extensions: &crate::RuntimeExtensions,
        row_locks: Arc<crate::row_locks::RowLockManager>,
        notification_hub: Arc<crate::NotificationHub>,
    ) -> StorageBackendResult<Self> {
        let mut engine = extensions.functions.with_catalog_declarations(|| {
            Self::build_persistent_session(storage_session, Some(provider), false, |session| {
                session.extensions = crate::RuntimeExtensions::shared_from(extensions);
            })
        })?;
        engine
            .session
            .statistics_worker
            .store(true, std::sync::atomic::Ordering::Release);
        let connection = uqa_execution::catalog::activity::BackendConnection::AutomaticAnalyze;
        let kind = connection.kind();
        *engine.session.activity_connection.write() = Some(connection);
        engine.install_database_services(row_locks, notification_hub)?;
        engine.session.cumulative.backend_connected(
            &engine.statistics.cumulative,
            engine.backend_process_id(),
            engine.session_id,
            kind,
        );
        Ok(engine)
    }

    pub(super) fn share_runtime_extensions(&mut self, extensions: &crate::RuntimeExtensions) {
        self.extensions = crate::RuntimeExtensions::shared_from(extensions);
        self.extensions
            .functions
            .attach(&self.session, &self.runtime.statement_gate);
    }

    pub(super) fn empty_persistent_session(
        storage_session: PersistentStorageSession,
        provider: Option<Arc<dyn PersistentStorageProvider>>,
    ) -> Self {
        Self::empty_persistent_session_with_retention(
            storage_session,
            provider,
            uqa_core::memory::MemoryBudget::new(
                uqa_storage::mvcc::VersionedSessionOptions::default().retained_bytes,
            ),
        )
    }

    pub(super) fn empty_persistent_session_with_retention(
        storage_session: PersistentStorageSession,
        provider: Option<Arc<dyn PersistentStorageProvider>>,
        retention: uqa_core::memory::MemoryBudget,
    ) -> Self {
        let PersistentStorageSession { catalog, backend } = storage_session;
        let cancellation = backend.write_cancellation().unwrap_or_default();
        let row_locks = Arc::new(crate::row_locks::RowLockManager::new());
        let notification_hub = Arc::new(crate::NotificationHub::default());
        let session = Arc::new(super::SessionContext::with_retention(
            super::initial_random_state(),
            retention,
        ));
        let session_id = row_locks
            .register_backend_activity(session.backend_process_id(), &session)
            .expect("new in-memory lock manager");
        let client_level = session.state.client_level();
        let mut runtime = super::QueryRuntime::with_cancellation(
            super::SQL_FUNCTION_DEPTH_LIMIT,
            cancellation,
            client_level,
            session.state.io_timing(),
        );
        runtime.diagnostics.attach_io_backend(
            row_locks
                .active_io()
                .backend(session.backend_process_id())
                .with_reporter(&session),
        );
        session.state.attach_cancellation(&runtime.cancellation);
        Self {
            storage: super::StorageContext::persistent(catalog, backend, provider),
            durable: super::DurableCatalogState::new().into_shared(),
            extensions: super::RuntimeExtensions::new(&session, &runtime.statement_gate),
            session,
            epochs: Arc::new(super::EpochCoordinator::new()),
            runtime,
            statistics: crate::statistics::shared_statistics(&row_locks),
            row_locks,
            notification_hub,
            session_id,
            owns_session_registration: true,
            query_table_snapshots: None,
            query_view_snapshots: None,
            query_sql_function_snapshots: None,
            query_catalog_snapshot: None,
            query_transaction_overlay: None,
            query_transaction_origin: None,
        }
    }

    /// Repair what earlier releases left inconsistent once a writer has restored the catalog: physical value indexes, partitions without the copies of their parent's foreign keys, and foreign keys without the constraints they derive on referenced partitions.
    fn repair_catalog_on_open(&self) -> StorageBackendResult<()> {
        self.repair_persistent_value_indexes_on_open()?;
        self.repair_partition_foreign_keys_on_open()?;
        self.repair_derived_constraints_on_open()
    }

    fn build_persistent_session(
        storage_session: PersistentStorageSession,
        provider: Option<Arc<dyn PersistentStorageProvider>>,
        initialize_catalog: bool,
        configure: impl FnOnce(&mut Self),
    ) -> StorageBackendResult<Self> {
        storage_session.validate_transaction_affinity()?;
        let restore_catalog = Arc::clone(&storage_session.catalog);
        let restore_backend = Arc::clone(&storage_session.backend);
        let mut engine = Self::empty_persistent_session(storage_session, provider);
        configure(&mut engine);
        if initialize_catalog {
            restore_backend.migrate_document_storage()?;
            // A physical change monitor can advance independently of the pinned session.
            // Its value before BEGIN is a safe lower bound for the restored snapshot.
            let version = restore_backend.catalog_change_version()?;
            // A clean restore remains read-only on backends that can promote a transaction, while backends without promotion reserve their writer before the atomic migration scan.
            restore_backend.begin_upgradeable_transaction()?;
            let restore_result = (|| {
                restore_catalog.initialize_storage()?;
                let cache_revisions = restore_catalog.cache_revisions()?;
                let read_view = restore_backend.read_view_revision()?;
                restore_backend.migrate_inverted_index_storage()?;
                Self::prepare_catalog_for_initial_restore(restore_catalog.as_ref())?;
                engine.restore_initial_catalog(restore_catalog.as_ref(), &restore_backend)?;
                uqa_execution::catalog::value_restoration::normalize_legacy_vectors(
                    restore_catalog.as_ref(),
                    restore_backend.as_ref(),
                    &engine,
                )?;
                engine.repair_reset_fts_storage(restore_catalog.as_ref())?;
                engine.initialize_catalog_constraint_tuples(&restore_catalog, &restore_backend)?;
                Ok((cache_revisions, read_view))
            })();
            let (cache_revisions, read_view) = match restore_result {
                Ok(revisions) => revisions,
                Err(error) => {
                    return match restore_backend.rollback_transaction() {
                        Ok(()) => Err(error),
                        Err(rollback_error) => Err(StorageBackendError::Other(format!(
                            "rollback initial catalog migration after `{error}` failed: {rollback_error}"
                        ))),
                    };
                }
            };
            if let Err(error) = restore_backend.commit_transaction() {
                return match restore_backend.rollback_transaction() {
                    Ok(()) => Err(error),
                    Err(rollback_error) => Err(StorageBackendError::Other(format!(
                        "rollback failed initial catalog migration commit `{error}`: {rollback_error}"
                    ))),
                };
            }

            *engine.epochs.storage_cache_revisions.lock() = cache_revisions;
            *engine.epochs.seen_storage_read_view.lock() = read_view;
            if let Some(version) = version {
                engine
                    .epochs
                    .seen_storage_change_version
                    .store(version, std::sync::atomic::Ordering::Release);
            }
            engine.repair_catalog_on_open()?;
            engine.restore_model_caches(restore_catalog.as_ref())?;
            return Ok(engine);
        }
        let version_before_read = if restore_backend.in_transaction() {
            None
        } else {
            let version = restore_backend.catalog_change_version()?;
            restore_backend.begin_read_transaction()?;
            restore_backend.pin_transaction_snapshot()?;
            Some(version)
        };
        // A load-only restore owns one read boundary. Registry validators may
        // resolve tables without recursively restoring a newer catalog. The
        // unpublished Engine releases this transaction on errors and unwinds.
        let read_view_before = restore_backend.read_view_revision()?;
        let cache_revisions_before = restore_catalog.cache_revisions()?;
        engine.restore_from_catalog(
            restore_catalog.as_ref(),
            &restore_backend,
            super::CatalogRestoreMode::LoadOnly,
        )?;
        // Eagerly and fallibly populate read caches. Once open succeeds,
        // cache misses mean absence rather than a swallowed catalog error.
        engine.restore_model_caches(restore_catalog.as_ref())?;
        // Certify the generations visible to this load-only transaction.
        let cache_revisions_after = restore_catalog.cache_revisions()?;
        if cache_revisions_before == cache_revisions_after {
            *engine.epochs.storage_cache_revisions.lock() = cache_revisions_after;
            let read_view_after = restore_backend.read_view_revision()?;
            if read_view_before == read_view_after {
                *engine.epochs.seen_storage_read_view.lock() = read_view_after;
            }
            if let Some(version) = restore_backend.catalog_change_version()? {
                engine
                    .epochs
                    .seen_storage_change_version
                    .store(version, std::sync::atomic::Ordering::Release);
            }
        }
        if let Some(before) = version_before_read {
            restore_backend.rollback_transaction()?;
            if restore_backend.catalog_change_version()? != before {
                // The restored definitions belong to the pinned snapshot,
                // even when the independent monitor saw a later commit.
                engine.epochs.seen_storage_change_version.store(
                    before.unwrap_or_default(),
                    std::sync::atomic::Ordering::Release,
                );
                *engine.epochs.seen_storage_read_view.lock() = None;
            }
        }
        Ok(engine)
    }

    pub(super) fn sqlite_open_error(err: StorageBackendError) -> SQLiteError {
        SQLiteError::from(err)
    }
}
