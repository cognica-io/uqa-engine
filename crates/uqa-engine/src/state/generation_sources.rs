//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction data supplies one source domain for matching table and catalog generations.

use super::{DurableCatalogSnapshot, SnapshotTableSources};
use crate::{NontransactionalSequenceSource, TableDataSnapshot};
use std::collections::BTreeMap;
use uqa_core::RelationIdentity;
use uqa_execution::catalog::{
    comments::snapshot::CommentCaptureSource, foreign::capture::ForeignTableCaptureSource,
    sequence::capture::SequenceCaptureSource, table_capture::TableMetadataCaptureSource,
};
use uqa_storage::{
    memory_capture::{MemoryCaptureCell, MemoryCaptureRegistry},
    StorageBackendResult,
};

mod catalogs;
pub(crate) use catalogs::PreparedCatalogs;
mod resources;

pub(crate) struct SnapshotSources {
    // Retire membership before the catalog sources it selects.
    tables: SnapshotTableSources,
    sequences: NontransactionalSequenceSource,
    foreign: MemoryCaptureCell<ForeignTableCaptureSource>,
    metadata: MemoryCaptureCell<TableMetadataCaptureSource>,
    comments: MemoryCaptureCell<CommentCaptureSource>,
    catalogs: catalogs::CatalogSources,
    resources: resources::ResourceSources,
}

impl SnapshotSources {
    pub(crate) fn new(
        registry: MemoryCaptureRegistry,
        physical_registry: &MemoryCaptureRegistry,
        tables: &BTreeMap<RelationIdentity, TableDataSnapshot>,
        durable: &DurableCatalogSnapshot,
    ) -> StorageBackendResult<Self> {
        let tables = SnapshotTableSources::new(registry, physical_registry, tables)?;
        Self::with_tables(tables, durable)
    }

    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(crate) fn live(
        tables: &super::TableRegistry,
        durable: &DurableCatalogSnapshot,
    ) -> StorageBackendResult<Self> {
        let (_, sources) = tables.snapshot_sources()?;
        Self::with_tables(sources, durable)
    }

    fn with_tables(
        tables: SnapshotTableSources,
        durable: &DurableCatalogSnapshot,
    ) -> StorageBackendResult<Self> {
        let registry = tables.registry();
        let sequences = std::sync::Arc::new(registry.cell(SequenceCaptureSource::from_catalog(
            durable.sequences.clone(),
        ))?);
        let catalogs = catalogs::CatalogSources::new(registry, durable)?;
        let resources = resources::ResourceSources::new(registry, durable)?;
        let foreign = registry.cell(ForeignTableCaptureSource {
            catalog: durable.foreign_catalog.clone(),
        })?;
        let metadata = registry.cell(TableMetadataCaptureSource::new(
            durable.catalog_indexes.clone(),
            durable.table_field_analyzers.clone(),
        ))?;
        let comments = registry.cell(CommentCaptureSource::new(&durable.comments))?;
        let mut sources = Self {
            tables,
            sequences,
            foreign,
            metadata,
            comments,
            catalogs,
            resources,
        };
        sources.tables.select(&sources.sequences.key()?)?;
        sources.tables.select(&sources.foreign.key()?)?;
        sources.tables.select(&sources.metadata.key()?)?;
        sources.tables.select(&sources.comments.key()?)?;
        sources.catalogs.select(&mut sources.tables)?;
        sources.resources.select(&mut sources.tables)?;
        Ok(sources)
    }

    pub(crate) fn sequence_history(&self) -> NontransactionalSequenceSource {
        self.sequences.clone()
    }

    pub(crate) fn graphs(&self) -> &super::MemoryGraphCatalog {
        self.resources.graphs()
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
type SequenceKey = uqa_storage::memory_capture::MemoryCaptureKey<
    uqa_storage::memory_capture::CapturedMemoryValue<
        uqa_execution::catalog::sequence::capture::CapturedSequences,
    >,
>;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
type ForeignKey = uqa_storage::memory_capture::MemoryCaptureKey<
    uqa_storage::memory_capture::CapturedMemoryValue<
        uqa_execution::catalog::foreign::registry::CapturedForeignCatalog,
    >,
>;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
type MetadataKey = uqa_storage::memory_capture::MemoryCaptureKey<
    uqa_storage::memory_capture::CapturedMemoryValue<
        uqa_execution::catalog::table_capture::CapturedTableMetadata,
    >,
>;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
type CommentKey = uqa_storage::memory_capture::MemoryCaptureKey<
    uqa_storage::memory_capture::CapturedMemoryValue<
        uqa_execution::catalog::comments::CapturedComments,
    >,
>;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) struct SnapshotCut {
    pub(crate) tables: super::SnapshotTableCut,
    pub(crate) prepared: uqa_storage::two_phase::CapturedJournal,
    pub(crate) origin_progress:
        std::sync::Arc<uqa_core::memory::Budgeted<uqa_storage::replication_log::ReplicationImage>>,
    pub(crate) multi_xacts: uqa_storage::mvcc::CapturedMultiXacts,
    pub(crate) catalog_oids: uqa_execution::catalog::identity::CapturedCatalogOidPosition,
    pub(crate) namespace_tuple_end:
        uqa_execution::catalog::identity::tuple_heap::CapturedTuplePosition,
    pub(crate) relation_tuple_ends: uqa_storage::memory_capture::CapturedMemoryValue<
        uqa_storage::catalog::RelationCatalogPositions,
    >,
    pub(crate) sequences: uqa_core::memory::Budgeted<SequenceKey>,
    pub(crate) foreign: uqa_core::memory::Budgeted<ForeignKey>,
    pub(crate) metadata: uqa_core::memory::Budgeted<MetadataKey>,
    pub(crate) comments: uqa_core::memory::Budgeted<CommentKey>,
    pub(crate) catalogs: uqa_core::memory::Budgeted<catalogs::CatalogKeys>,
    pub(crate) resources: uqa_core::memory::Budgeted<resources::ResourceKeys>,
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
impl std::ops::Deref for SnapshotCut {
    type Target = super::SnapshotTableCut;

    fn deref(&self) -> &Self::Target {
        &self.tables
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
impl SnapshotSources {
    pub(crate) fn capture(
        &self,
        engine: &crate::Engine,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<SnapshotCut> {
        let key = self.sequences.key()?;
        let memory = control
            .memory()
            .reserve(size_of::<SequenceKey>() + key.retained_source_bytes())?;
        let catalogs = self.catalogs.keys(control)?;
        let resources = self.resources.keys(control)?;
        let foreign = self.foreign.key()?;
        let foreign_memory = control
            .memory()
            .reserve(size_of::<ForeignKey>() + foreign.retained_source_bytes())?;
        let metadata = self.metadata.key()?;
        let metadata_memory = control
            .memory()
            .reserve(size_of::<MetadataKey>() + metadata.retained_source_bytes())?;
        let comments = self.comments.key()?;
        let comment_memory = control
            .memory()
            .reserve(size_of::<CommentKey>() + comments.retained_source_bytes())?;
        let locks = &engine.row_locks;
        let groups = engine
            .storage
            .memory_multi_xacts
            .as_ref()
            .expect("memory snapshot source");
        // Hold the position through the table cut so autonomous changes cannot
        // move the origin log across that snapshot boundary.
        let journal = engine
            .storage
            .memory_prepared
            .as_deref()
            .expect("memory snapshot source")
            .read();
        let prepared = journal.capture(control)?;
        let origin = engine
            .storage
            .memory_origin_log
            .as_deref()
            .expect("memory snapshot source")
            .read();
        let origin_progress = uqa_core::memory::Budgeted::new(
            origin.clone(),
            control.memory().reserve(origin.as_ref().len())?,
        )
        .into_shared()?;
        let ((((tables, multi_xacts), catalog_oids), namespace_tuple_end), relation_tuple_ends) =
            locks.relation_heaps().capture_with(control, || {
                locks.namespace_heap().capture_with(control, || {
                    locks.catalog_oids().capture_with(control, || {
                        groups.capture_with(control, || self.tables.capture(control))
                    })
                })
            })?;
        drop(origin);
        drop(journal);
        Ok(SnapshotCut {
            prepared,
            origin_progress,
            tables,
            multi_xacts,
            catalog_oids,
            namespace_tuple_end,
            relation_tuple_ends,
            sequences: uqa_core::memory::Budgeted::new(key, memory),
            foreign: uqa_core::memory::Budgeted::new(foreign, foreign_memory),
            metadata: uqa_core::memory::Budgeted::new(metadata, metadata_memory),
            comments: uqa_core::memory::Budgeted::new(comments, comment_memory),
            catalogs,
            resources,
        })
    }
}
