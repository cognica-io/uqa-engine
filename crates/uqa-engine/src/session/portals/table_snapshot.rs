//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained table state keeps the selected storage owner's snapshot handles.

use super::{DocumentStore, Engine, InvertedIndex, SQLError, TableState};
use uqa_execution::catalog::large_objects::PageSelection;
use uqa_storage::ReadOnlySnapshot;

/// Catalog definitions remain complete even when a portal scans no user table.
/// The view holds immutable metadata Arcs, independently of row/index snapshots.
pub(crate) struct RetainedCatalogSnapshot {
    pub(crate) durable: crate::state::DurableCatalogSnapshot,
    pub(crate) read_view: uqa_execution::catalog::CatalogReadView,
}

impl std::ops::Deref for RetainedCatalogSnapshot {
    type Target = crate::state::DurableCatalogSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.durable
    }
}

impl Engine {
    pub(super) fn capture_session_portal_catalog_snapshot(
        &self,
        dependencies: &super::SessionPortalTableDependencies,
    ) -> Result<super::SessionPortalCatalogSnapshot, SQLError> {
        if let Some(snapshot) = &self.query_catalog_snapshot {
            return Ok(std::sync::Arc::clone(snapshot));
        }
        let mut snapshot = self.durable.snapshot();
        snapshot.graphs = self
            .freeze_graph_read_handles(dependencies.graphs.as_ref(), dependencies.graph_catalog)?;
        let tables = self.storage.tables.read();
        let mut read_view = self.catalog_read_view_from(&snapshot, &tables);
        drop(tables);
        let pages = match &dependencies.large_objects {
            None => PageSelection::All,
            Some(selected) if selected.is_empty() => PageSelection::None,
            Some(selected) => PageSelection::Objects(selected),
        };
        if dependencies.graph_catalog || !matches!(pages, PageSelection::None) {
            read_view =
                self.retain_catalog_rows_at(read_view, pages, Some(&snapshot.large_object_pages))?;
        }
        Ok(std::sync::Arc::new(RetainedCatalogSnapshot {
            durable: snapshot,
            read_view,
        }))
    }

    pub(crate) fn query_retention_control(
        &self,
    ) -> Result<uqa_storage::read_control::StorageReadControl, SQLError> {
        use uqa_storage::read_control::StorageReadControl;
        if let Some(control) = self
            .storage
            .backend
            .as_ref()
            .and_then(|backend| backend.retention_control())
        {
            return Ok(StorageReadControl::new(
                control.memory(),
                &self.runtime.cancellation,
            ));
        }
        if self.versioned_backend_transactions() {
            return Err(SQLError::Internal(
                "versioned backend omitted its retention allowance".into(),
            ));
        }
        Ok(StorageReadControl::new(
            &self.session.query_retention,
            &self.runtime.cancellation,
        ))
    }

    pub(crate) fn capture_query_document_changes(
        &self,
        table: &TableState,
        desired: uqa_execution::query::document_changes::DocumentSelection,
    ) -> Result<uqa_execution::query::document_changes::DocumentChanges, SQLError> {
        use uqa_execution::query::document_changes::DocumentChanges;
        use uqa_execution::storage_errors::storage_error;
        let control = self.query_retention_control()?;
        let source = table.document_store.read();
        if self.storage.backend.is_none() || self.versioned_backend_transactions() {
            DocumentChanges::default().with_retained_vectors(
                source
                    .snapshot()
                    .map_err(|error| storage_error("capture private document source", &error))?,
                desired,
                &table.columns.read(),
                &*table.vector_indexes.read(),
                &control,
            )
        } else {
            DocumentChanges::capture_owned(source.as_ref(), desired, &control)
        }
        .map_err(|error| storage_error("capture private document changes", &error))
    }

    pub(super) fn with_query_snapshot_schema<T>(
        &self,
        metadata: &TableState,
        operation: impl FnOnce(
            &uqa_execution::query::table_snapshot::SnapshotSchema<'_>,
        ) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let columns = metadata.columns.snapshot();
        let text_fields = metadata.fts_fields.snapshot();
        let text_revisions = metadata.inverted_index.read();
        let vector_dimensions = metadata.vector_indexes.read();
        operation(&uqa_execution::query::table_snapshot::SnapshotSchema {
            generated: crate::generated::GeneratedColumnCatalog::generated_catalog(self),
            columns,
            text_fields: &text_fields,
            text_revisions: text_revisions.as_ref(),
            vector_dimensions: &*vector_dimensions,
        })
    }

    pub(super) fn retain_query_table(
        data: &std::sync::Arc<TableState>,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<std::sync::Arc<TableState>, SQLError> {
        let document_store = data
            .document_store
            .read()
            .snapshot()
            .map_err(|error| super::portal_snapshot_error("documents", &error))?;
        let inverted_index = data
            .inverted_index
            .read()
            .snapshot_with_control(control)
            .map_err(|error| super::portal_snapshot_error("inverted index", &error))?;
        let vector_indexes = uqa_execution::query::table_snapshot::retain_vector_indexes(
            &*data.vector_indexes.read(),
            control,
        )?;
        Ok(Self::query_table_with_storage(
            data,
            Box::new(ReadOnlySnapshot::new(document_store)),
            Box::new(ReadOnlySnapshot::new(inverted_index)),
            vector_indexes,
            data.doc_count_cache
                .load(std::sync::atomic::Ordering::Acquire),
            data.doc_count_dirty
                .load(std::sync::atomic::Ordering::Acquire),
        ))
    }

    pub(super) fn query_table_with_storage(
        metadata: &std::sync::Arc<TableState>,
        document_store: Box<dyn DocumentStore>,
        inverted_index: Box<dyn InvertedIndex>,
        vector_indexes: uqa_storage::vector_index::VectorIndexes,
        doc_count: u64,
        doc_count_dirty: bool,
    ) -> std::sync::Arc<TableState> {
        std::sync::Arc::new(TableState {
            _image_memory: None,
            lifecycle_id: std::sync::atomic::AtomicU64::new(metadata.lifecycle_id()),
            object_id: metadata.object_id(),
            security: crate::state::TableMetadataCell::new(metadata.security()),
            storage_generation: crate::state::CatalogCell::new(*metadata.storage_generation.read()),
            document_store: uqa_storage::memory_capture::MemoryCaptureCell::new(
                document_store.into(),
            ),
            inverted_index: uqa_storage::memory_capture::MemoryCaptureCell::new(
                inverted_index.into(),
            ),
            vector_indexes: uqa_storage::memory_capture::MemoryCaptureCell::new(vector_indexes),
            fts_fields: crate::state::TableMetadataCell::from_generation(
                metadata.fts_fields.generation(),
            ),
            columns: crate::state::TableDefinitionCell::from_generation(
                metadata.columns.generation(),
            ),
            columns_declared: crate::state::CatalogCell::from_snapshot(
                metadata.columns_declared.snapshot(),
            ),
            next_id: crate::state::CatalogCell::new(*metadata.next_id.read()),
            heap_retirements: crate::state::CatalogCell::from_snapshot(
                metadata.heap_retirements.snapshot(),
            ),
            tuple_versions: metadata.tuple_versions.clone(),
            maps_integer_keys: crate::state::CatalogCell::new(*metadata.maps_integer_keys.read()),
            analyzer: crate::state::CatalogCell::from_snapshot(metadata.analyzer.snapshot()),
            column_stats: crate::state::CatalogCell::from_snapshot(
                metadata.column_stats.snapshot(),
            ),
            column_stats_loaded: crate::state::CatalogCell::new(
                *metadata.column_stats_loaded.read(),
            ),
            column_stats_dirty: crate::state::CatalogCell::new(*metadata.column_stats_dirty.read()),
            statistics_maintenance: crate::state::CatalogCell::new(
                metadata.statistics_maintenance.read().clone(),
            ),
            table_checks: crate::state::TableDefinitionCell::from_generation(
                metadata.table_checks.generation(),
            ),
            row_security: crate::state::TableDefinitionCell::from_generation(
                metadata.row_security.generation(),
            ),
            foreign_keys: crate::state::TableMetadataCell::from_generation(
                metadata.foreign_keys.generation(),
            ),
            storage_options: crate::state::TableMetadataCell::from_generation(
                metadata.storage_options.generation(),
            ),
            key_constraints: crate::state::TableMetadataCell::from_generation(
                metadata.key_constraints.generation(),
            ),
            hierarchy: crate::state::TableDefinitionCell::from_generation(
                metadata.hierarchy.generation(),
            ),
            value_indexes: uqa_storage::memory_capture::MemoryCaptureCell::new(
                uqa_execution::catalog::index::value::ValueIndexes::default(),
            ),
            doc_count_cache: std::sync::atomic::AtomicU64::new(doc_count),
            doc_count_dirty: std::sync::atomic::AtomicBool::new(doc_count_dirty),
            persistence: metadata.persistence,
            on_commit: metadata.on_commit,
            catalog_oids: metadata.recorded_catalog_oids(),
            row_type_array_name: crate::state::TableMetadataCell::from_generation(
                metadata.row_type_array_name.generation(),
            ),
            dropped_attributes: crate::state::TableMetadataCell::from_generation(
                metadata.dropped_attributes.generation(),
            ),
        })
    }
}
