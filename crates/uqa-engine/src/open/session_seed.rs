//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind independent physical sessions to immutable committed catalog definitions.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use uqa_storage::{PersistentStorageProvider, PersistentStorageSession, StorageBackendResult};

use crate::state::CatalogCell;
use crate::{Engine, TableState};

impl Engine {
    pub(super) fn session_from_shared_catalog(
        &self,
        storage: &PersistentStorageSession,
        provider: &Arc<dyn PersistentStorageProvider>,
    ) -> StorageBackendResult<Option<Self>> {
        uqa_execution::schema::constraints::restoration::validate_constraint_formats(
            storage.catalog.as_ref(),
        )?;
        let source_backend = self
            .storage
            .backend
            .as_ref()
            .expect("persistent session source");
        let before = source_backend.catalog_change_version()?;
        if !before.is_some_and(|version| {
            version
                == self
                    .epochs
                    .seen_storage_change_version
                    .load(Ordering::Acquire)
        }) {
            return Ok(None);
        }
        let epochs = self.epochs.published_epochs();
        let cache_revisions = self.epochs.storage_cache_revisions.lock().clone();
        let read_view = self.epochs.seen_storage_read_view.lock().clone();
        let mut session = Self::empty_persistent_session(
            PersistentStorageSession::new(
                Arc::clone(&storage.catalog),
                Arc::clone(&storage.backend),
            ),
            Some(Arc::clone(provider)),
        );
        session.share_runtime_extensions(&self.extensions);
        session.durable.restore(&self.durable.snapshot());
        session.runtime.physical_index_cache = self.runtime.physical_index_cache.clone();
        uqa_execution::catalog::foreign::restoration::retain_durable_registry(&session)?;
        session.rebind_graph_stores()?;
        for (relation, source) in self.storage.tables.read().iter() {
            if source.persistence == uqa_sql::ast::RelationPersistence::Temporary {
                continue;
            }
            let name = relation.qualified_name();
            let table = self.bind_shared_session_table(storage, &name, source)?;
            session
                .storage
                .tables
                .write()
                .insert(relation.clone(), Arc::clone(&table))?;
            let vector_fields = source
                .vector_indexes
                .read()
                .iter()
                .map(|(field, index)| (field.clone(), index.dimensions()))
                .collect();
            session.bind_persistent_table_indexes(&name, &table, vector_fields)?;
        }
        // Compare the source monitor with itself: providers need not use
        // comparable generation numbers across independent monitor handles.
        let session_version = storage.backend.catalog_change_version()?;
        if before != source_backend.catalog_change_version()?
            || epochs != self.epochs.published_epochs()
        {
            return Ok(None);
        }
        if let Some(version) = session_version {
            session
                .epochs
                .seen_storage_change_version
                .store(version, Ordering::Release);
        }
        *session.epochs.storage_cache_revisions.lock() = cache_revisions;
        if let Some(current) = storage.backend.read_view_revision()? {
            if read_view.as_ref() == Some(&current)
                && source_backend.read_view_revision()?.as_ref() == Some(&current)
            {
                *session.epochs.seen_storage_read_view.lock() = Some(current);
            }
        }
        Ok(Some(session))
    }

    fn bind_shared_session_table(
        &self,
        storage: &PersistentStorageSession,
        name: &str,
        source: &TableState,
    ) -> StorageBackendResult<Arc<TableState>> {
        let analyzer = source.analyzer.read().configuration().clone();
        Ok(Arc::new(TableState {
            _image_memory: None,
            lifecycle_id: AtomicU64::new(crate::next_table_lifecycle_id()),
            object_id: source.object_id(),
            security: crate::state::TableMetadataCell::from_generation(
                source.security.generation(),
            ),
            storage_generation: crate::state::CatalogCell::new(*source.storage_generation.read()),
            document_store: uqa_storage::memory_capture::MemoryCaptureCell::new(
                storage.backend.document_store(name).into(),
            ),
            inverted_index: uqa_storage::memory_capture::MemoryCaptureCell::new(
                self.open_text_index(Some(storage.backend.as_ref()), name, analyzer)?
                    .into(),
            ),
            // Bind catalog-selected vector stores after installing the table, which DiskANN restoration needs for its owner and resource handles.
            vector_indexes: uqa_storage::memory_capture::MemoryCaptureCell::new(
                std::collections::BTreeMap::new().into(),
            ),
            fts_fields: crate::state::TableMetadataCell::from_generation(
                source.fts_fields.generation(),
            ),
            columns: crate::state::TableDefinitionCell::from_generation(
                source.columns.generation(),
            ),
            columns_declared: CatalogCell::from_snapshot(source.columns_declared.snapshot()),
            next_id: crate::state::CatalogCell::new(*source.next_id.read()),
            heap_retirements: crate::state::CatalogCell::from_snapshot(
                source.heap_retirements.snapshot(),
            ),
            tuple_versions: crate::state::TableTupleVersions::persistent(storage.backend.clone()),
            maps_integer_keys: crate::state::CatalogCell::new(*source.maps_integer_keys.read()),
            analyzer: CatalogCell::from_snapshot(source.analyzer.snapshot()),
            column_stats: CatalogCell::from_snapshot(source.column_stats.snapshot()),
            column_stats_loaded: crate::state::CatalogCell::new(*source.column_stats_loaded.read()),
            column_stats_dirty: crate::state::CatalogCell::new(*source.column_stats_dirty.read()),
            statistics_maintenance: crate::state::CatalogCell::new(
                source.statistics_maintenance.read().clone(),
            ),
            table_checks: crate::state::TableDefinitionCell::from_generation(
                source.table_checks.generation(),
            ),
            row_security: crate::state::TableDefinitionCell::from_generation(
                source.row_security.generation(),
            ),
            foreign_keys: crate::state::TableMetadataCell::from_generation(
                source.foreign_keys.generation(),
            ),
            storage_options: crate::state::TableMetadataCell::from_generation(
                source.storage_options.generation(),
            ),
            key_constraints: crate::state::TableMetadataCell::from_generation(
                source.key_constraints.generation(),
            ),
            hierarchy: crate::state::TableDefinitionCell::from_generation(
                source.hierarchy.generation(),
            ),
            value_indexes: uqa_storage::memory_capture::MemoryCaptureCell::new(
                uqa_execution::catalog::index::value::ValueIndexes::default(),
            ),
            doc_count_cache: AtomicU64::new(source.doc_count_cache.load(Ordering::Acquire)),
            doc_count_dirty: AtomicBool::new(source.doc_count_dirty.load(Ordering::Acquire)),
            persistence: source.persistence,
            on_commit: source.on_commit,
            catalog_oids: source.recorded_catalog_oids(),
            row_type_array_name: crate::state::TableMetadataCell::from_generation(
                source.row_type_array_name.generation(),
            ),
            dropped_attributes: crate::state::TableMetadataCell::from_generation(
                source.dropped_attributes.generation(),
            ),
        }))
    }
}
