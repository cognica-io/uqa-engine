//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Pure-Rust redb implementation of UQA's ordered Key/Value storage contract.
//!
//! [`RedbStorage`] owns one database and implements
//! [`uqa_storage::PersistentStorageProvider`]. Every opened engine session gets
//! an independent [`RedbKeyValueStore`] transaction state while sharing the
//! same MVCC database.

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_target;
mod error;
mod file;
mod mvcc;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use redb::Database;
use uqa_storage::{
    CatalogFacade, KeyValueCatalog, KeyValueStorageBackend, KeyValueStore,
    PersistentStorageBackend, PersistentStorageIdentity, PersistentStorageProvider,
    PersistentStorageSession, StorageBackendError, StorageBackendResult,
};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use backup_target::RedbBackupTarget;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use mvcc::backup_import::{RedbBackupImport, RedbBackupImportStep};
pub use mvcc::RedbRecordStore;
pub use uqa_storage::mvcc::{VersionedKeyValueStore as RedbKeyValueStore, VersionedSessionOptions};

use error::redb_error;
use uqa_storage::read_control::{CancellationToken, StorageReadControl};

/// Shared redb database owner and engine-session factory.
#[derive(Clone)]
pub struct RedbStorage {
    records: Arc<RedbRecordStore>,
    identity: PathBuf,
    options: VersionedSessionOptions,
}

impl RedbStorage {
    /// Open an existing redb database or create a new one at `path`.
    pub fn open(path: impl AsRef<Path>) -> StorageBackendResult<Self> {
        Self::open_with_options(path, VersionedSessionOptions::default())
    }

    /// Open with an explicit per-session retention limit. Private changes beyond half of it move into temporary files encrypted with a key that exists only in memory; no plaintext reaches disk.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: VersionedSessionOptions,
    ) -> StorageBackendResult<Self> {
        Self::open_with_builder(path.as_ref(), options, &Database::builder())
    }

    /// Open a file with a controlled physical page-cache size for allocation tests.
    #[cfg(feature = "test-support")]
    pub fn open_with_page_cache(path: &Path, bytes: usize) -> StorageBackendResult<Self> {
        Self::open_with_builder(
            path,
            VersionedSessionOptions::default(),
            Database::builder().set_cache_size(bytes),
        )
    }

    fn open_with_builder(
        path: &Path,
        options: VersionedSessionOptions,
        builder: &redb::Builder,
    ) -> StorageBackendResult<Self> {
        let database =
            Arc::new(file::open(builder, path, file::OpenMode::Create).map_err(redb_error)?);
        let records = RedbRecordStore::new(database)
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        Self::from_records(path, records, options)
    }

    /// Open a closed, consistent backup as a new database history. Every prior provider, session, snapshot and serializable participant for `path` must be closed; redb's exclusive file ownership enforces this before any restore mutation.
    ///
    /// Retain `request` outside the database before calling. Retry that same request after an error because the durable transition may have completed. A retry after completion preserves new receipts and writes. A separate restoration requires a new request. Ordinary reopen uses `open` or `open_with_options` and preserves the existing incarnation and outcomes.
    pub fn open_restored(
        path: impl AsRef<Path>,
        request: uqa_storage::mvcc::DatabaseRestore,
        options: VersionedSessionOptions,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        let path = path.as_ref();
        let database =
            file::open(&Database::builder(), path, file::OpenMode::Existing).map_err(redb_error)?;
        let records = mvcc::restore::open(database, request, control)
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        Self::from_records(path, records, options)
    }

    fn from_records(
        path: &Path,
        records: RedbRecordStore,
        options: VersionedSessionOptions,
    ) -> StorageBackendResult<Self> {
        records
            .migrate_key_value()
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        let identity = std::fs::canonicalize(path).map_err(|error| {
            StorageBackendError::Other(format!(
                "canonicalize redb database `{}`: {error}",
                path.display()
            ))
        })?;
        Ok(Self {
            records: Arc::new(records),
            identity,
            options,
        })
    }

    /// Create an independent logical session without acquiring a physical writer.
    pub fn store(&self) -> RedbKeyValueStore {
        self.store_with_cancellation(&CancellationToken::new())
    }

    fn store_with_cancellation(&self, cancellation: &CancellationToken) -> RedbKeyValueStore {
        RedbKeyValueStore::new_with_cancellation(
            self.records.clone(),
            Some(PersistentStorageIdentity::File(self.identity.clone())),
            self.options,
            cancellation.clone(),
        )
    }

    /// Share the record persistence used by this owner's Key/Value and catalog sessions.
    pub fn record_store(&self) -> uqa_storage::mvcc::VersionResult<RedbRecordStore> {
        Ok((*self.records).clone())
    }

    /// Capture an online Key/Value image through this already-open owner. Each export call closes its physical read window before returning; independent sessions continue to write. Repository publication, fresh import and public Engine backup admission are separate lifecycle owners.
    pub fn capture_backup_image(
        &self,
        control: &StorageReadControl,
    ) -> uqa_storage::backup::BackupResult<uqa_storage::key_value::KeyValueBackupImage> {
        use uqa_storage::mvcc::VersionedPersistence;
        let snapshot = self.records.capture_backup_snapshot(control)?.ok_or(
            uqa_storage::backup::BackupError::Unsupported("redb backup snapshot"),
        )?;
        uqa_storage::key_value::KeyValueBackupImage::new(
            snapshot,
            uqa_storage::backup::ImageProvider::Redb,
            control,
        )
    }
}

impl PersistentStorageProvider for RedbStorage {
    fn backup_capabilities(&self) -> uqa_storage::backup::BackupCapabilities {
        uqa_storage::backup::BackupCapabilities {
            export: cfg!(any(windows, all(unix, not(target_os = "emscripten")))),
            import: cfg!(any(windows, all(unix, not(target_os = "emscripten")))),
            snapshot_fingerprints: true,
        }
    }

    fn capture_backup_image(
        &self,
        control: &StorageReadControl,
    ) -> uqa_storage::backup::BackupResult<uqa_storage::backup::OwnedBackupImage> {
        uqa_storage::backup::OwnedBackupImage::capture(control, || {
            RedbStorage::capture_backup_image(self, control)
        })
    }

    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        self.open_session_with_cancellation(&CancellationToken::new())
    }

    fn open_session_with_cancellation(
        &self,
        cancellation: &CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        let store: Arc<dyn KeyValueStore> = Arc::new(self.store_with_cancellation(cancellation));
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> =
            Arc::new(KeyValueStorageBackend::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        Ok(Some(PersistentStorageIdentity::File(self.identity.clone())))
    }
}
