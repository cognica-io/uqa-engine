//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `SQLite` persistence and connection affinity for common logical Key/Value sessions.

use std::{path::Path, sync::Arc};

use crate::{ManagedConnection, Result as SQLiteResult};
use uqa_storage::mvcc::{StorageTransactionId, VersionedKeyValueStore, VersionedSessionOptions};
use uqa_storage::read_control::{KeyValueReadVisitor, StorageReadControl, ValueReadVisitor};
use uqa_storage::{
    CatalogFacade, KeyValueBatch, KeyValueCatalog, KeyValueStorageBackend, KeyValueStore,
    PersistentStorageBackend, PersistentStorageIdentity, PersistentStorageProvider,
    PersistentStorageSession, StorageBackendResult,
};

/// A logical byte-store session sharing transaction state with its managed connection clones.
#[derive(Clone)]
pub struct SQLiteKeyValueStore {
    conn: ManagedConnection,
    records: Arc<VersionedKeyValueStore>,
}

impl SQLiteKeyValueStore {
    pub fn open(path: &Path) -> SQLiteResult<Self> {
        Self::new(ManagedConnection::open(path)?)
    }

    pub fn open_in_memory() -> SQLiteResult<Self> {
        Self::new(ManagedConnection::open_in_memory()?)
    }

    pub fn new(conn: ManagedConnection) -> SQLiteResult<Self> {
        Self::with_options(conn, VersionedSessionOptions::default())
    }

    /// Bind the connection and every existing clone to one bounded logical session.
    pub fn with_options(
        conn: ManagedConnection,
        options: VersionedSessionOptions,
    ) -> SQLiteResult<Self> {
        let records = conn.bind_records(options)?;
        Ok(Self { conn, records })
    }

    pub fn connection(&self) -> ManagedConnection {
        self.conn.clone()
    }

    pub fn new_session(&self) -> Self {
        self.new_session_with_cancellation(&uqa_core::CancellationToken::new())
    }

    pub fn new_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Self {
        let conn = self.conn.new_session_with_cancellation(cancellation);
        let records = conn
            .bind_records(self.records.options())
            .expect("a fresh connection inherits the same logical session configuration");
        Self { conn, records }
    }

    pub fn pending_commit(&self) -> Option<StorageTransactionId> {
        self.records.pending_commit()
    }
}

impl uqa_storage::mvcc::IdentifierAllocator for SQLiteKeyValueStore {
    fn identifier_watermark(&self, namespace: &[u8]) -> StorageBackendResult<Option<u64>> {
        self.conn
            .with_records(|store| store.identifier_watermark(namespace))
    }

    fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: uqa_storage::mvcc::IdentifierRequest,
    ) -> StorageBackendResult<uqa_storage::mvcc::IdentifierAllocation> {
        self.conn
            .with_records(|store| store.allocate_identifiers(namespace, request))
    }

    fn observe_identifier(
        &self,
        namespace: &[u8],
        value: u64,
    ) -> StorageBackendResult<uqa_storage::mvcc::ObservedIdentifier> {
        self.conn
            .with_records(|store| store.observe_identifier(namespace, value))
    }
}

impl KeyValueStore for SQLiteKeyValueStore {
    fn resource_leases(&self) -> Option<&dyn uqa_storage::mvcc::ResourceLeaseProvider> {
        self.records.resource_leases()
    }

    fn auxiliary_encryption_key(&self) -> Option<uqa_storage::StorageEncryptionKey> {
        self.conn.auxiliary_encryption_key()
    }

    fn retention_control(&self) -> Option<uqa_storage::read_control::StorageReadControl> {
        Some(self.records.retention_control())
    }

    fn checkpoint_statistics(&self) -> Option<&uqa_storage::checkpoints::CheckpointStatistics> {
        self.conn.checkpoint_statistics()
    }

    fn notification_publications(
        &self,
    ) -> Option<&dyn uqa_storage::notifications::NotificationPublicationStore> {
        Some(&self.conn)
    }

    fn serializable_session(&self) -> Option<&dyn uqa_storage::mvcc::SerializableSession> {
        Some(&self.conn)
    }

    fn two_phase_session(&self) -> Option<&dyn uqa_storage::two_phase::TwoPhaseSession> {
        Some(&self.conn)
    }

    fn vacuum(&self) -> StorageBackendResult<()> {
        self.conn.vacuum().map_err(Into::into)
    }

    fn reclaim_version_prefix(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        self.records.reclaim_version_prefix(prefix, control)
    }

    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        self.conn.reclaim_obsolete().map_err(Into::into)
    }

    fn finish_reclamation(
        &self,
        scope: uqa_storage::StorageReclamation,
    ) -> StorageBackendResult<()> {
        self.conn.finish_reclamation(scope).map_err(Into::into)
    }

    fn write_cancellation(&self) -> Option<uqa_core::CancellationToken> {
        self.records.write_cancellation()
    }

    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        cancellation.check()?;
        Ok(Arc::new(self.new_session_with_cancellation(cancellation)))
    }

    fn open_controlled_session(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        let conn = self.conn.new_controlled_session(control)?;
        let records = conn.bind_records(self.records.options())?;
        Ok(Arc::new(Self { conn, records }))
    }

    fn open_retained_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        let conn = self.conn.new_retained_read_session(cancellation)?;
        Ok(Arc::new(Self::with_options(conn, self.records.options())?))
    }

    fn capture_committed_read_boundary(
        &self,
    ) -> StorageBackendResult<Arc<uqa_storage::mvcc::CommittedReadBoundary>> {
        self.conn.capture_committed_read_boundary()
    }

    fn open_read_session_with_private_changes(
        &self,
        boundary: &uqa_storage::mvcc::CommittedReadBoundary,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        let conn = self
            .conn
            .new_read_session_with_private_changes(boundary, cancellation)?;
        Ok(Arc::new(Self::with_options(conn, self.records.options())?))
    }

    fn transaction_model(&self) -> uqa_storage::StorageTransactionModel {
        self.records.transaction_model()
    }

    fn refresh_transaction_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.refresh_transaction_snapshot(cancellation))
    }
    fn refresh_sql_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.refresh_sql_snapshot(cancellation))
    }

    fn identifier_allocator(&self) -> Option<&dyn uqa_storage::mvcc::IdentifierAllocator> {
        Some(self)
    }

    fn tuple_version_marks(&self) -> Option<&dyn uqa_storage::mvcc::TupleVersionMarks> {
        Some(&self.conn)
    }

    fn multi_xacts(&self) -> Option<&dyn uqa_storage::mvcc::MultiXactStore> {
        Some(&self.conn)
    }

    fn with_read_view(
        &self,
        read: &mut uqa_storage::key_value::KeyValueReadScope<'_>,
    ) -> StorageBackendResult<()> {
        self.conn.with_records(|store| store.with_read_view(read))
    }

    fn with_mutation(
        &self,
        mutate: &mut uqa_storage::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.conn.with_records(|store| store.with_mutation(mutate))
    }

    fn try_with_transaction_mutation(
        &self,
        mutate: &mut uqa_storage::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<bool> {
        self.conn
            .with_records(|store| store.try_with_transaction_mutation(mutate))
    }

    fn with_versioned_mutation(
        &self,
        mutate: &mut uqa_storage::key_value::KeyValueVersionedMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.with_versioned_mutation(mutate))
    }

    fn with_mutation_revision(
        &self,
        prefixes: &[&[u8]],
        mutate: &mut uqa_storage::key_value::KeyValueMutation<'_>,
    ) -> StorageBackendResult<Option<uqa_storage::key_value::KeyValueReadRevision>> {
        self.conn
            .with_records(|store| store.with_mutation_revision(prefixes, mutate))
    }

    fn transaction_affinity(&self) -> Option<uqa_storage::StorageSessionAffinity> {
        Some(self.records.session_affinity())
    }

    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        self.records.storage_identity()
    }

    fn open_session(&self) -> StorageBackendResult<Arc<dyn KeyValueStore>> {
        Ok(Arc::new(self.new_session()))
    }

    fn get(&self, key: &[u8]) -> StorageBackendResult<Option<Vec<u8>>> {
        self.conn.with_records(|store| store.get(key))
    }

    fn contains_key(&self, key: &[u8]) -> StorageBackendResult<bool> {
        self.conn.with_records(|store| store.contains_key(key))
    }

    fn contains_prefix_budgeted(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.conn
            .with_records(|store| store.contains_prefix_budgeted(prefix, control))
    }

    fn visit_value(
        &self,
        key: &[u8],
        control: &StorageReadControl,
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.visit_value(key, control, visit))
    }

    fn visit_value_bounded(
        &self,
        key: &[u8],
        max_bytes: usize,
        control: &StorageReadControl,
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.visit_value_bounded(key, max_bytes, control, visit))
    }

    fn visit_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
        control: &StorageReadControl,
        visit: &mut KeyValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.conn
            .with_records(|store| store.visit_prefix_after(prefix, after, limit, control, visit))
    }

    fn put(&self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.conn.with_records(|store| store.put(key, value))
    }

    fn delete(&self, key: &[u8]) -> StorageBackendResult<()> {
        self.conn.with_records(|store| store.delete(key))
    }

    fn delete_prefix(&self, prefix: &[u8]) -> StorageBackendResult<usize> {
        self.conn.with_records(|store| store.delete_prefix(prefix))
    }

    fn scan_prefix(&self, prefix: &[u8]) -> StorageBackendResult<Vec<(Vec<u8>, Vec<u8>)>> {
        self.conn.with_records(|store| store.scan_prefix(prefix))
    }

    fn scan_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> StorageBackendResult<Vec<(Vec<u8>, Vec<u8>)>> {
        self.conn
            .with_records(|store| store.scan_prefix_after(prefix, after, limit))
    }

    fn scan_prefix_keys_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> StorageBackendResult<Vec<Vec<u8>>> {
        self.conn
            .with_records(|store| store.scan_prefix_keys_after(prefix, after, limit))
    }

    fn first_prefix_after(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
    ) -> StorageBackendResult<Option<(Vec<u8>, Vec<u8>)>> {
        self.conn
            .with_records(|store| store.first_prefix_after(prefix, after))
    }

    fn batch(&self) -> Box<dyn KeyValueBatch + '_> {
        Box::new(SQLiteKeyValueBatch {
            connection: &self.conn,
            batch: self.records.batch(),
        })
    }

    fn begin_transaction(&self) -> StorageBackendResult<()> {
        self.conn.begin_transaction().map_err(Into::into)
    }

    fn begin_read_transaction(&self) -> StorageBackendResult<()> {
        self.conn.begin_record_read().map_err(Into::into)
    }

    fn begin_upgradeable_transaction(&self) -> StorageBackendResult<()> {
        self.conn.begin_deferred_transaction().map_err(Into::into)
    }

    fn in_transaction(&self) -> bool {
        self.conn.in_transaction()
    }

    fn transaction_has_written(&self) -> StorageBackendResult<bool> {
        self.conn.transaction_has_written().map_err(Into::into)
    }

    fn change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.conn.data_version().map_err(Into::into)
    }

    fn catalog_change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.conn.catalog_change_version().map_err(Into::into)
    }

    fn read_view_revision(
        &self,
    ) -> StorageBackendResult<Option<uqa_storage::key_value::KeyValueReadRevision>> {
        self.conn.read_view_revision().map_err(Into::into)
    }

    fn completed_commit(&self) -> Option<uqa_storage::mvcc::CommitReceipt> {
        self.conn.completed_commit()
    }

    fn completed_publication(&self) -> Option<uqa_storage::mvcc::RecordCommitPublication> {
        self.conn.completed_publication()
    }

    fn change_version_monitor_is_nonblocking(&self) -> StorageBackendResult<bool> {
        Ok(true)
    }

    fn pin_transaction_snapshot(&self) -> StorageBackendResult<()> {
        self.conn.pin_transaction_snapshot().map_err(Into::into)
    }

    fn prepare_transaction_commit(&self) -> StorageBackendResult<()> {
        self.conn.prepare_transaction_commit().map_err(Into::into)
    }

    fn commit_transaction(&self) -> StorageBackendResult<()> {
        self.conn.commit_transaction().map_err(Into::into)
    }

    fn rollback_transaction(&self) -> StorageBackendResult<()> {
        self.conn.rollback_transaction().map_err(Into::into)
    }

    fn savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.conn.savepoint(name).map_err(Into::into)
    }

    fn release_savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.conn.release_savepoint(name).map_err(Into::into)
    }

    fn rollback_to_savepoint(&self, name: &str) -> StorageBackendResult<()> {
        self.conn.rollback_to_savepoint(name).map_err(Into::into)
    }
}

struct SQLiteKeyValueBatch<'a> {
    connection: &'a ManagedConnection,
    batch: Box<dyn KeyValueBatch + 'a>,
}

impl KeyValueBatch for SQLiteKeyValueBatch<'_> {
    fn serializable_participant(&self) -> Option<uqa_storage::mvcc::SerializableTransactionId> {
        self.batch.serializable_participant()
    }
    fn put_unused(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.batch.put_unused(key, value)
    }
    fn observe_serializable_write(
        &mut self,
        predicate: uqa_storage::mvcc::SerializablePredicate<'_>,
    ) -> StorageBackendResult<()> {
        self.batch.observe_serializable_write(predicate)
    }
    fn require_unchanged(&mut self, key: &[u8]) -> StorageBackendResult<()> {
        self.batch.require_unchanged(key)
    }
    fn require_observed(
        &mut self,
        key: &[u8],
        revision: &uqa_storage::key_value::KeyValueReadRevision,
    ) -> StorageBackendResult<()> {
        self.batch.require_observed(key, revision)
    }
    fn put_observed(
        &mut self,
        key: &[u8],
        value: &[u8],
        revision: &uqa_storage::key_value::KeyValueReadRevision,
    ) -> StorageBackendResult<()> {
        self.batch.put_observed(key, value, revision)
    }
    fn put_with_retained_source(
        &mut self,
        key: &[u8],
        value: &[u8],
        source: Arc<dyn uqa_storage::key_value::KeyValueRead + Send + Sync>,
    ) -> StorageBackendResult<()> {
        self.batch.put_with_retained_source(key, value, source)
    }
    fn touch_marker(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.batch.touch_marker(key, value)
    }
    fn invalidate_diskann_origin(&mut self, key: &[u8]) -> StorageBackendResult<()> {
        self.batch.invalidate_diskann_origin(key)
    }
    fn observe_identifier(&mut self, namespace: &[u8], value: u64) -> StorageBackendResult<()> {
        self.batch.observe_identifier(namespace, value)
    }
    fn inherit_identifiers(&mut self, from: &[u8], to: &[u8]) -> StorageBackendResult<()> {
        self.batch.inherit_identifiers(from, to)
    }
    fn ivf_mutation(
        &mut self,
        metadata: &[u8],
        mutation: uqa_storage::ivf_index::IVFMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.batch.ivf_mutation(metadata, mutation)
    }
    fn preview_ivf_record(&mut self, key: &[u8], value: Option<&[u8]>) -> StorageBackendResult<()> {
        self.batch.preview_ivf_record(key, value)
    }
    fn preview_ivf_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.preview_ivf_prefix(prefix)
    }
    fn fence_ivf_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.fence_ivf_prefix(prefix)
    }
    fn hnsw_mutation(
        &mut self,
        metadata: &[u8],
        mutation: uqa_storage::hnsw_index::HNSWMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.batch.hnsw_mutation(metadata, mutation)
    }
    fn preview_hnsw_record(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> StorageBackendResult<()> {
        self.batch.preview_hnsw_record(key, value)
    }
    fn preview_hnsw_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.preview_hnsw_prefix(prefix)
    }
    fn fence_hnsw_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.fence_hnsw_prefix(prefix)
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.batch.put(key, value)
    }
    /// Stage an additive canonical vector summary with the ordinal records.
    fn replace_vector_sum(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.batch.replace_vector_sum(key, value)
    }

    fn replace_model_counter(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        self.batch.replace_model_counter(key, value)
    }
    fn replace_statistics_maintenance(
        &mut self,
        key: &[u8],
        value: &[u8],
    ) -> StorageBackendResult<()> {
        self.batch.replace_statistics_maintenance(key, value)
    }
    fn delete(&mut self, key: &[u8]) -> StorageBackendResult<()> {
        self.batch.delete(key)
    }
    fn delete_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.delete_prefix(prefix)
    }
    fn replace_occurrence_record(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> StorageBackendResult<()> {
        self.batch.replace_occurrence_record(key, value)
    }
    fn invalidate_occurrence_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        self.batch.invalidate_occurrence_prefix(prefix)
    }
    fn occurrence_document(&mut self, table: &str, document: u64) -> StorageBackendResult<()> {
        self.batch.occurrence_document(table, document)
    }
    fn reset_occurrences(&mut self, table: &str) -> StorageBackendResult<()> {
        self.batch.reset_occurrences(table)
    }
    fn fence_record(&mut self, key: &[u8]) -> StorageBackendResult<()> {
        self.batch.fence_record(key)
    }
    fn graph_mutation(
        &mut self,
        mutation: uqa_storage::mvcc::GraphMutation<'_>,
    ) -> StorageBackendResult<()> {
        self.batch.graph_mutation(mutation)
    }
    fn preview_graph_invalidation(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> StorageBackendResult<()> {
        self.batch.preview_graph_invalidation(key, value)
    }
    fn replace_graph_cache(
        &mut self,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> StorageBackendResult<()> {
        self.batch.replace_graph_cache(key, value)
    }
    fn commit(self: Box<Self>) -> StorageBackendResult<()> {
        let Self { connection, batch } = *self;
        connection.with_records(|_| batch.commit())
    }
}

#[cfg(test)]
#[path = "key_value/controlled/tests.rs"]
mod controlled_tests;

/// Shared `SQLite` `KeyValue` storage handle with catalog and backend factories.
#[derive(Clone)]
pub struct SQLiteKeyValueStorage {
    store: Arc<SQLiteKeyValueStore>,
}

pub type SQLiteKeyValueCatalog = KeyValueCatalog;
pub type SQLiteKeyValueStorageBackend = KeyValueStorageBackend;

impl SQLiteKeyValueStorage {
    pub fn open(path: &Path) -> SQLiteResult<Self> {
        Self::open_with_options(path, VersionedSessionOptions::default())
    }

    pub fn open_with_options(path: &Path, options: VersionedSessionOptions) -> SQLiteResult<Self> {
        Self::from_connection_with_options(ManagedConnection::open(path)?, options)
    }

    pub fn open_in_memory() -> SQLiteResult<Self> {
        Ok(Self {
            store: Arc::new(SQLiteKeyValueStore::open_in_memory()?),
        })
    }

    pub fn from_connection(conn: ManagedConnection) -> SQLiteResult<Self> {
        Self::from_connection_with_options(conn, VersionedSessionOptions::default())
    }

    pub fn from_connection_with_options(
        conn: ManagedConnection,
        options: VersionedSessionOptions,
    ) -> SQLiteResult<Self> {
        Ok(Self {
            store: Arc::new(SQLiteKeyValueStore::with_options(conn, options)?),
        })
    }

    pub fn store(&self) -> Arc<SQLiteKeyValueStore> {
        Arc::clone(&self.store)
    }

    pub fn catalog(&self) -> SQLiteKeyValueCatalog {
        let store: Arc<dyn KeyValueStore> = self.store.clone();
        KeyValueCatalog::new(store)
    }

    pub fn backend(&self) -> SQLiteKeyValueStorageBackend {
        let store: Arc<dyn KeyValueStore> = self.store.clone();
        KeyValueStorageBackend::new(store)
    }

    /// Capture a committed Key/Value image in any supported file mode. Export uses logical retention and closes each physical read window before returning, including compressed rollback-journal connections. Private session writes are excluded.
    pub fn capture_backup_image(
        &self,
        control: &StorageReadControl,
    ) -> uqa_storage::backup::BackupResult<uqa_storage::key_value::KeyValueBackupImage> {
        let snapshot = self.store.records.capture_backup_snapshot(control)?.ok_or(
            uqa_storage::backup::BackupError::Unsupported("SQLite KV backup snapshot"),
        )?;
        uqa_storage::key_value::KeyValueBackupImage::new(
            snapshot,
            uqa_storage::backup::ImageProvider::SQLiteKV,
            control,
        )
    }
}

impl PersistentStorageProvider for SQLiteKeyValueStorage {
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
            SQLiteKeyValueStorage::capture_backup_image(self, control)
        })
    }

    fn auxiliary_encryption_key(&self) -> Option<uqa_storage::StorageEncryptionKey> {
        self.store.conn.auxiliary_encryption_key()
    }

    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        self.open_session_with_cancellation(&uqa_core::CancellationToken::new())
    }

    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        let store: Arc<dyn KeyValueStore> =
            Arc::new(self.store.new_session_with_cancellation(cancellation));
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> =
            Arc::new(KeyValueStorageBackend::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn storage_identity(
        &self,
    ) -> StorageBackendResult<Option<uqa_storage::PersistentStorageIdentity>> {
        self.store.connection().storage_identity()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uqa_analysis::standard_analyzer;
    use uqa_core::Value;
    use uqa_storage::catalog::{ColumnStatsInput, TableSchema};
    use uqa_storage::{
        CatalogFacade, PersistentStorageBackend, VectorIndexOpenMode, VectorIndexSpec,
    };

    use super::*;

    #[test]
    fn mutation_revisions_preserve_sqlite_undo_and_failed_evaluation() {
        let store = SQLiteKeyValueStore::open_in_memory().unwrap();
        uqa_storage::key_value::conformance::verify_mutation_revisions(&store).unwrap();
        uqa_storage::key_value::conformance::verify_mutation_revision_concurrency(
            &store,
            &store.new_session(),
        )
        .unwrap();
    }

    #[test]
    fn foreign_server_metadata_preserves_snapshots_undo_and_reopen() {
        use uqa_storage::key_value::conformance::{
            verify_foreign_server_reopen, verify_foreign_server_rows,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("foreign-servers.sqlite3");
        {
            let storage = SQLiteKeyValueStore::open(&path).unwrap();
            let a: Arc<dyn KeyValueStore> = Arc::new(storage.new_session());
            let b: Arc<dyn KeyValueStore> = Arc::new(storage.new_session());
            verify_foreign_server_rows(&a, &b).unwrap();
        }
        let store: Arc<dyn KeyValueStore> = Arc::new(SQLiteKeyValueStore::open(&path).unwrap());
        verify_foreign_server_reopen(&store).unwrap();
    }

    #[test]
    fn sqlite_key_value_store_round_trips_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keyvalue.sqlite3");
        {
            let store = SQLiteKeyValueStore::open(&path).unwrap();
            store.put(b"apple/1", b"red").unwrap();
            store.put(b"apple/2", b"green").unwrap();
            store.put(b"banana/1", b"yellow").unwrap();
            store.put(&[0x10, 0xff, 0x01], b"binary-prefix").unwrap();
            store.put(&[0x11, 0x00], b"binary-neighbour").unwrap();
            assert_eq!(store.get(b"apple/1").unwrap().as_deref(), Some(&b"red"[..]));
            assert_eq!(store.scan_prefix(b"apple/").unwrap().len(), 2);
            assert_eq!(
                store
                    .scan_prefix_keys_after(b"apple/", Some(b"apple/1"), 1)
                    .unwrap(),
                vec![b"apple/2".to_vec()]
            );
            assert_eq!(
                store
                    .scan_prefix_keys_after(b"apple/", Some(b"a"), 2)
                    .unwrap(),
                vec![b"apple/1".to_vec(), b"apple/2".to_vec()]
            );
            assert_eq!(
                store
                    .scan_prefix_keys_after(b"apple/", Some(b"z"), 2)
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(
                store.first_prefix_after(b"apple/", Some(b"a")).unwrap(),
                Some((b"apple/1".to_vec(), b"red".to_vec()))
            );
            assert_eq!(
                store
                    .scan_prefix_keys_after(b"apple/", None, 0)
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(store.scan_prefix(&[0x10, 0xff]).unwrap().len(), 1);
            store.delete_prefix(&[0x10, 0xff]).unwrap();
            assert_eq!(
                store.get(&[0x11, 0x00]).unwrap().as_deref(),
                Some(&b"binary-neighbour"[..])
            );
        }
        {
            let store = SQLiteKeyValueStore::open(&path).unwrap();
            assert_eq!(
                store.get(b"apple/2").unwrap().as_deref(),
                Some(&b"green"[..])
            );
            store.delete_prefix(b"apple/").unwrap();
            assert!(store.get(b"apple/1").unwrap().is_none());
            assert_eq!(
                store.get(b"banana/1").unwrap().as_deref(),
                Some(&b"yellow"[..])
            );
        }
    }

    #[test]
    fn sqlite_store_passes_the_reusable_backend_contract() {
        let directory = tempfile::tempdir().unwrap();
        let reader =
            SQLiteKeyValueStore::open(&directory.path().join("conformance.sqlite3")).unwrap();
        let writer = reader.new_session();
        uqa_storage::key_value::conformance::verify_store(&reader).unwrap();
        uqa_storage::key_value::conformance::verify_session_isolation(&reader, &writer).unwrap();
    }

    #[test]
    fn sqlite_key_value_batch_is_atomic() {
        let store = SQLiteKeyValueStore::open_in_memory().unwrap();
        let mut batch = store.batch();
        batch.put(b"k1", b"v1").unwrap();
        batch.put(b"k2", b"v2").unwrap();
        batch.commit().unwrap();
        assert_eq!(store.get(b"k1").unwrap().as_deref(), Some(&b"v1"[..]));

        store.begin_transaction().unwrap();
        store.put(b"k3", b"v3").unwrap();
        store.rollback_transaction().unwrap();
        assert!(store.get(b"k3").unwrap().is_none());
    }

    #[test]
    fn sqlite_key_value_storage_supports_existing_store_contracts() {
        let storage = SQLiteKeyValueStorage::open_in_memory().unwrap();
        let backend = storage.backend();

        let mut docs = backend.document_store("articles");
        docs.put(
            1,
            BTreeMap::from([("title".to_string(), Value::Str("rust search".into()))]),
        )
        .unwrap();
        assert_eq!(
            docs.get_field(1, "title").unwrap(),
            Some(Value::Str("rust search".into()))
        );

        let mut index = backend.inverted_index("articles", standard_analyzer("english"));
        index
            .add_document(1, BTreeMap::from([("title".into(), "rust search".into())]))
            .unwrap();
        assert_eq!(index.doc_freq("title", "rust").unwrap(), 1);

        let mut vectors = backend
            .vector_index(
                "articles",
                "embedding",
                2,
                VectorIndexSpec::BruteForce,
                VectorIndexOpenMode::Create,
            )
            .unwrap();
        vectors.add(1, vec![1.0, 0.0]).unwrap();
        vectors.add(2, vec![0.0, 1.0]).unwrap();
        let hits = vectors.search_knn(&[1.0, 0.0], 1).unwrap();
        assert_eq!(hits.entries()[0].doc_id, 1);
    }

    #[test]
    fn sqlite_key_value_catalog_supports_existing_registry_contracts() {
        let storage = SQLiteKeyValueStorage::open_in_memory().unwrap();
        let catalog = storage.catalog();
        catalog.set_metadata("schema_version", "keyvalue").unwrap();
        catalog.save_schema("public").unwrap();
        catalog
            .save_table(&TableSchema {
                relation: uqa_storage::RelationIdentity::new("public", "docs"),
                security: uqa_storage::RelationSecurityRow::legacy("uqa"),
                object_id: [1; 16],
                storage_generation: [1; 16],
                analyzer_json: "{}".into(),
                fts_fields: vec!["title".into()],
                vector_fields: Vec::new(),
                columns_json: "[]".into(),
                constraints_json: String::new(),
            })
            .unwrap();
        catalog
            .save_analyzer("ko", "{\"name\":\"standard\"}")
            .unwrap();
        catalog
            .save_table_field_analyzer("docs", "title", "index", "ko")
            .unwrap();
        catalog
            .save_foreign_server("fs", "memory", "{\"root\":\"/tmp\"}")
            .unwrap();
        catalog
            .save_catalog_index(
                &uqa_storage::RelationIdentity::new("public", "idx_docs_title"),
                "gin",
                "public.docs",
                "[\"title\"]",
                "{}",
            )
            .unwrap();
        catalog
            .save_column_stats(ColumnStatsInput::basic(
                "docs",
                "title",
                4,
                0,
                Some("a"),
                Some("z"),
                10,
            ))
            .unwrap();

        assert_eq!(
            catalog.get_metadata("schema_version").unwrap().as_deref(),
            Some("keyvalue")
        );
        assert_eq!(
            catalog.load_tables().unwrap()[0].relation.qualified_name(),
            "public.docs"
        );
        assert_eq!(catalog.load_analyzers().unwrap()[0].0, "ko");
        assert_eq!(catalog.load_foreign_servers().unwrap()[0].0, "fs");
        assert_eq!(
            catalog.load_catalog_indexes().unwrap()[0]
                .relation
                .qualified_name(),
            "public.idx_docs_title"
        );
        assert_eq!(
            catalog.load_column_stats("docs").unwrap()[0].distinct_count,
            4
        );
    }
}
