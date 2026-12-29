//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent-storage facade that assembles the key/value adapters.

use super::{
    btree_index, Analyzer, Arc, BTreeMap, DocId, DocumentStore, InvertedIndex, KeyValueCatalog,
    KeyValueDocumentStore, KeyValueHNSWIndex, KeyValueIVFIndex, KeyValueInvertedIndex,
    KeyValueStore, KeyValueVectorIndex, PersistentStorageBackend, PersistentStorageIdentity,
    StorageBackendResult, Value, VectorIndex, VectorIndexOpenMode, VectorIndexSpec,
};
use crate::{CatalogFacade, PersistentStorageSession};

/// Persistent storage factory implemented over [`KeyValueStore`].
#[derive(Clone)]
pub struct KeyValueStorageBackend {
    store: Arc<dyn KeyValueStore>,
}

impl KeyValueStorageBackend {
    pub fn new(store: Arc<dyn KeyValueStore>) -> Self {
        Self { store }
    }

    pub fn store(&self) -> Arc<dyn KeyValueStore> {
        Arc::clone(&self.store)
    }
}

impl PersistentStorageBackend for KeyValueStorageBackend {
    fn auxiliary_encryption_key(&self) -> Option<crate::StorageEncryptionKey> {
        self.store.auxiliary_encryption_key()
    }

    fn retention_control(&self) -> Option<crate::read_control::StorageReadControl> {
        self.store.retention_control()
    }

    fn checkpoint_statistics(&self) -> Option<&crate::checkpoints::CheckpointStatistics> {
        self.store.checkpoint_statistics()
    }

    fn notification_publications(
        &self,
    ) -> Option<&dyn crate::notifications::NotificationPublicationStore> {
        self.store.notification_publications()
    }

    fn serializable_session(&self) -> Option<&dyn crate::mvcc::SerializableSession> {
        self.store.serializable_session()
    }

    fn two_phase_session(&self) -> Option<&dyn crate::two_phase::TwoPhaseSession> {
        self.store.two_phase_session()
    }

    fn reclaim_relation_versions(
        &self,
        name: &str,
        _namespace: crate::document_store::identifiers::DocumentIdNamespace,
        range: crate::RelationVersionRange<'_>,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        match range {
            crate::RelationVersionRange::Documents => {
                let prefix = super::codec::document_key_prefix_controlled(name, control)?;
                self.store.reclaim_version_prefix(&prefix, control)
            }
            crate::RelationVersionRange::BTreeEntries(field) => {
                let prefix = super::codec::string_key_with_control(
                    super::index_keys::btree_entry_tag(field),
                    [name, field.name()],
                    &control.production_control(),
                )?;
                self.store.reclaim_version_prefix(&prefix, control)
            }
        }
    }

    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        self.store.reclaim_obsolete()
    }

    fn finish_reclamation(&self, scope: crate::StorageReclamation) -> StorageBackendResult<()> {
        self.store.finish_reclamation(scope)
    }

    fn vacuum(&self) -> StorageBackendResult<()> {
        self.store.vacuum()
    }

    fn write_cancellation(&self) -> Option<uqa_core::CancellationToken> {
        self.store.write_cancellation()
    }

    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        let store = self.store.open_session_with_cancellation(cancellation)?;
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> = Arc::new(Self::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn open_controlled_session(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<PersistentStorageSession> {
        let store = self.store.open_controlled_session(control)?;
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> = Arc::new(Self::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn open_retained_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        let store = self.store.open_retained_read_session(cancellation)?;
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> = Arc::new(Self::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn capture_committed_read_boundary(
        &self,
    ) -> StorageBackendResult<Arc<crate::mvcc::CommittedReadBoundary>> {
        self.store.capture_committed_read_boundary()
    }

    fn open_read_session_with_private_changes(
        &self,
        boundary: &crate::mvcc::CommittedReadBoundary,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        let store = self
            .store
            .open_read_session_with_private_changes(boundary, cancellation)?;
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> = Arc::new(Self::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn transaction_model(&self) -> crate::StorageTransactionModel {
        self.store.transaction_model()
    }

    fn supports_concurrent_pinned_read_and_write(&self) -> bool {
        self.store.transaction_model().is_versioned()
    }

    fn identifier_allocator(&self) -> Option<&dyn crate::mvcc::IdentifierAllocator> {
        self.store.identifier_allocator()
    }

    fn model_store(&self) -> Option<&dyn crate::model_records::ModelStore> {
        self.transaction_model().is_versioned().then_some(self)
    }

    fn tuple_version_marks(&self) -> Option<&dyn crate::mvcc::TupleVersionMarks> {
        self.store.tuple_version_marks()
    }

    fn multi_xacts(&self) -> Option<&dyn crate::mvcc::MultiXactStore> {
        self.store.multi_xacts()
    }

    fn transaction_affinity(&self) -> Option<crate::StorageSessionAffinity> {
        self.store.transaction_affinity()
    }

    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        self.store.storage_identity()
    }

    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        let store = self.store.open_session()?;
        let catalog: Arc<dyn CatalogFacade> = Arc::new(KeyValueCatalog::new(Arc::clone(&store)));
        let backend: Arc<dyn PersistentStorageBackend> = Arc::new(Self::new(store));
        Ok(PersistentStorageSession::new(catalog, backend))
    }

    fn document_store(&self, table: &str) -> Box<dyn DocumentStore> {
        Box::new(KeyValueDocumentStore::new(Arc::clone(&self.store), table))
    }

    fn document_store_with_control(
        &self,
        table: crate::StorageName,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::StorageHandle<dyn DocumentStore>> {
        table.check_control(control)?;
        let memory = control
            .memory()
            .reserve(size_of::<KeyValueDocumentStore>())?;
        let value: Box<dyn DocumentStore> =
            Box::new(KeyValueDocumentStore::from_name(self.store.clone(), table));
        let value = uqa_core::memory::Budgeted::new(value, memory);
        control.check()?;
        Ok(value.into())
    }

    fn migrate_document_storage(&self) -> StorageBackendResult<()> {
        KeyValueDocumentStore::migrate_legacy_storage(self.store.as_ref())
    }

    fn inverted_index(&self, table: &str, analyzer: Analyzer) -> Box<dyn InvertedIndex> {
        Box::new(KeyValueInvertedIndex::new(
            Arc::clone(&self.store),
            table,
            analyzer,
        ))
    }

    fn inverted_index_with_bindings(
        &self,
        table: &str,
        bindings: crate::inverted_index::AnalyzerBindings,
    ) -> StorageBackendResult<Box<dyn InvertedIndex>> {
        Ok(Box::new(KeyValueInvertedIndex::with_bindings(
            Arc::clone(&self.store),
            table,
            bindings,
        )))
    }

    fn inverted_index_with_control(
        &self,
        table: crate::StorageName,
        default: crate::inverted_index::AnalyzerDefault,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::StorageHandle<dyn InvertedIndex>> {
        table.check_control(control)?;
        let memory = control
            .memory()
            .reserve(size_of::<KeyValueInvertedIndex>())?;
        let value: Box<dyn InvertedIndex> = Box::new(KeyValueInvertedIndex::with_control(
            self.store.clone(),
            table,
            default,
            control,
        )?);
        let value = uqa_core::memory::Budgeted::new(value, memory);
        control.check()?;
        Ok(value.into())
    }

    fn migrate_inverted_index_storage(&self) -> StorageBackendResult<()> {
        KeyValueInvertedIndex::migrate_legacy_storage(self.store.as_ref())
    }

    fn migrate_vector_storage(&self, catalog: &dyn CatalogFacade) -> StorageBackendResult<()> {
        crate::vector_index::migrate_field_summaries(catalog, |table, field, dimensions| {
            KeyValueVectorIndex::new(self.store(), table, field, dimensions).migrate_summary()
        })
    }

    fn vector_index(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
        mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        match spec {
            VectorIndexSpec::DiskANN(_) => Err(crate::StorageBackendError::Other(
                "DiskANN requires an actual catalog binding".into(),
            )),
            VectorIndexSpec::BruteForce => Ok(Box::new(KeyValueVectorIndex::new(
                Arc::clone(&self.store),
                table,
                field,
                dimensions,
            ))),
            VectorIndexSpec::IVF(params) => match mode {
                VectorIndexOpenMode::Create => Ok(Box::new(KeyValueIVFIndex::create(
                    Arc::clone(&self.store),
                    table,
                    field,
                    dimensions,
                    params,
                )?)),
                VectorIndexOpenMode::Restore => Ok(Box::new(KeyValueIVFIndex::restore(
                    Arc::clone(&self.store),
                    table,
                    field,
                    dimensions,
                    params,
                )?)),
            },
            VectorIndexSpec::HNSW(params) => match mode {
                VectorIndexOpenMode::Create => Ok(Box::new(KeyValueHNSWIndex::create(
                    Arc::clone(&self.store),
                    table,
                    field,
                    dimensions,
                    params,
                )?)),
                VectorIndexOpenMode::Restore => Ok(Box::new(KeyValueHNSWIndex::restore(
                    Arc::clone(&self.store),
                    table,
                    field,
                    dimensions,
                    params,
                )?)),
            },
        }
    }

    fn canonical_vector_index_with_control(
        &self,
        table: crate::StorageName,
        field: crate::StorageName,
        dimensions: u32,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::StorageHandle<dyn VectorIndex>> {
        table.check_control(control)?;
        field.check_control(control)?;
        let memory = control.memory().reserve(size_of::<KeyValueVectorIndex>())?;
        let value: Box<dyn VectorIndex> = Box::new(KeyValueVectorIndex::from_names(
            self.store.clone(),
            table,
            field,
            dimensions,
        ));
        let value = uqa_core::memory::Budgeted::new(value, memory);
        control.check()?;
        Ok(value.into())
    }

    fn diskann_index(
        &self,
        binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        options: crate::diskann_index::DiskANNIndexOptions,
        temporary: &crate::diskann_index::build::DiskANNTemporaryBudget,
        mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        let canonical = super::KeyValueDiskANNCanonical::new(
            self.store.clone(),
            binding.table,
            binding.field,
            binding.dimensions,
        )?;
        if mode == VectorIndexOpenMode::Create {
            canonical.create_index(
                binding.index,
                &*binding.resolver,
                options,
                temporary,
                binding.control,
            )?;
        }
        let handle = canonical.bind(
            binding.index.clone(),
            binding.resolver,
            options.read,
            binding.control,
        )?;
        Ok(Box::new(crate::diskann_index::PersistentDiskANNIndex::new(
            handle, options, temporary,
        )?))
    }

    fn diskann_journal_pruner(
        &self,
        binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        max_record_bytes: usize,
    ) -> StorageBackendResult<Box<dyn crate::diskann_index::changes::DiskANNJournalPruner>> {
        super::KeyValueDiskANNCanonical::new(
            self.store.clone(),
            binding.table,
            binding.field,
            binding.dimensions,
        )?
        .journal_pruner(
            binding.index,
            binding.resolver,
            max_record_bytes,
            binding.control,
        )
    }

    fn diskann_maintenance_source(
        &self,
        binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        max_record_bytes: usize,
    ) -> StorageBackendResult<Box<dyn crate::diskann_index::maintenance::DiskANNMaintenanceSource>>
    {
        super::KeyValueDiskANNCanonical::new(
            self.store.clone(),
            binding.table,
            binding.field,
            binding.dimensions,
        )?
        .maintenance_source(
            binding.index,
            binding.resolver,
            max_record_bytes,
            binding.control,
        )
    }

    fn retire_diskann_index(
        &self,
        binding: crate::diskann_index::DiskANNIndexBinding<'_>,
    ) -> StorageBackendResult<()> {
        super::KeyValueDiskANNCanonical::new(
            self.store.clone(),
            binding.table,
            binding.field,
            binding.dimensions,
        )?
        .retire_index(binding.index, &*binding.resolver, binding.control)
    }

    fn drop_vector_index_metadata(&self, table: &str, field: &str) -> StorageBackendResult<()> {
        KeyValueIVFIndex::drop_metadata(self.store.as_ref(), table, field)
    }

    fn persists_btree_indexes(&self) -> bool {
        true
    }

    fn load_btree_index(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
    ) -> StorageBackendResult<Option<Vec<(DocId, Value)>>> {
        btree_index::load(self.store.as_ref(), table, field)
    }

    fn btree_index_fields(&self, table: &str) -> StorageBackendResult<Vec<crate::ValueIndexKey>> {
        btree_index::fields(self.store.as_ref(), table)
    }

    fn visit_btree_index_entries(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
        visit: &mut dyn FnMut(DocId, Value) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<bool> {
        btree_index::visit_entries(self.store.as_ref(), table, field, visit)
    }

    fn read_btree_index_entry(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
        doc_id: DocId,
    ) -> StorageBackendResult<crate::ValueIndexEntry> {
        btree_index::read_entry(self.store.as_ref(), table, field, doc_id)
    }

    fn replace_btree_index(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
        values: &[(DocId, Value)],
    ) -> StorageBackendResult<()> {
        btree_index::replace(self.store.as_ref(), table, field, values)
    }

    fn replace_btree_indexes(
        &self,
        table: &str,
        indexes: &[(&crate::ValueIndexKey, &[(DocId, Value)])],
    ) -> StorageBackendResult<()> {
        btree_index::replace_many(self.store.as_ref(), table, indexes)
    }

    fn apply_btree_index_write(
        &self,
        table: &str,
        doc_id: DocId,
        values: Option<&BTreeMap<crate::ValueIndexKey, Value>>,
    ) -> StorageBackendResult<()> {
        btree_index::apply_write(self.store.as_ref(), table, doc_id, values)
    }

    fn drop_btree_index(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
    ) -> StorageBackendResult<()> {
        btree_index::drop_index(self.store.as_ref(), table, field)
    }

    fn clear_btree_indexes(&self, table: &str) -> StorageBackendResult<()> {
        btree_index::clear_entries(self.store.as_ref(), table)
    }

    fn begin_transaction(&self) -> StorageBackendResult<()> {
        self.store.begin_transaction()
    }

    fn begin_read_transaction(&self) -> StorageBackendResult<()> {
        // The backend contract is a read-first hint; the byte-store's read transaction is strictly read-only.
        self.store.begin_upgradeable_transaction()
    }

    fn begin_upgradeable_transaction(&self) -> StorageBackendResult<()> {
        self.store.begin_upgradeable_transaction()
    }

    fn refresh_transaction_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.store.refresh_transaction_snapshot(cancellation)
    }
    fn refresh_sql_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.store.refresh_sql_snapshot(cancellation)
    }

    fn in_transaction(&self) -> bool {
        self.store.in_transaction()
    }

    fn transaction_has_written(&self) -> StorageBackendResult<bool> {
        self.store.transaction_has_written()
    }

    fn change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.store.change_version()
    }

    fn catalog_change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.store.catalog_change_version()
    }

    fn read_view_revision(
        &self,
    ) -> StorageBackendResult<Option<crate::key_value::KeyValueReadRevision>> {
        self.store.read_view_revision()
    }

    fn committed_data_revision(
        &self,
    ) -> StorageBackendResult<Option<crate::CommittedDataRevision>> {
        // This backend's Key/Value catalog exposes no physical cache-generation
        // table. The invoking Engine still requires its data-only dirty state.
        Ok(self
            .completed_publication()
            .map(crate::CommittedDataRevision::from_publication))
    }

    fn completed_publication(&self) -> Option<crate::mvcc::RecordCommitPublication> {
        self.store.completed_publication()
    }

    fn change_version_monitor_is_nonblocking(&self) -> StorageBackendResult<bool> {
        self.store.change_version_monitor_is_nonblocking()
    }

    fn pin_transaction_snapshot(&self) -> StorageBackendResult<()> {
        self.store.pin_transaction_snapshot()
    }

    fn prepare_transaction_commit(&self) -> StorageBackendResult<()> {
        self.store.prepare_transaction_commit()
    }

    fn commit_transaction(&self) -> StorageBackendResult<()> {
        self.store.commit_transaction()
    }

    fn rollback_transaction(&self) -> StorageBackendResult<()> {
        self.store.rollback_transaction()
    }

    fn savepoint(&self, id: crate::StorageSavepointId) -> StorageBackendResult<()> {
        self.store.savepoint(&id.backend_name())
    }

    fn release_savepoint(&self, id: crate::StorageSavepointId) -> StorageBackendResult<()> {
        self.store.release_savepoint(&id.backend_name())
    }

    fn rollback_to_savepoint(&self, id: crate::StorageSavepointId) -> StorageBackendResult<()> {
        self.store.rollback_to_savepoint(&id.backend_name())
    }
}
