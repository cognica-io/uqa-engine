//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan and prune the admitted heap and its indexes for an ordinary VACUUM.

use super::scan::{RelationProgress, RelationScan, ScanProgress};
use crate::catalog::index::physical::PhysicalIndexDefinitions;
mod dead_items;
mod visibility;
use dead_items::DeadItems;
use std::sync::Arc;
use uqa_core::memory::BudgetedHashSet;
use uqa_sql::{
    ast::ColumnDef, catalog::backend_progress::vacuum::Phase, maintenance::IndexCleanup,
};
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace, read_control::StorageReadControl,
    DocumentStore, PersistentStorageBackend, RelationVersionRange, StorageBackendError,
    StorageBackendResult, ValueIndexKey,
};
pub use visibility::{HeapRetirementView, HeapVisibility};

pub trait VacuumProgress: ScanProgress {
    fn phase(&self, phase: Phase, indexes: i64);
    fn index_cleaned(&self);
    fn heap_reclaimed(&self);
    fn dead_items(&self, count: i64, bytes: i64);
    fn index_vacuum_finished(&self);
    fn vacuuming_block(&self, block: u32);
}

pub struct VacuumHeap<'a> {
    pub name: &'a str,
    pub blocks: i64,
    pub namespace: DocumentIdNamespace,
    pub visibility: Option<&'a HeapVisibility>,
    pub backend: Option<&'a dyn PersistentStorageBackend>,
    pub versions: Option<Box<dyn uqa_storage::mvcc::TupleVersionScan>>,
    pub directory: Option<&'a dyn uqa_storage::mvcc::TupleVersionDirectory>,
    pub columns: &'a [ColumnDef],
}

/// Population observed by a single VACUUM scan, after index cleanup.
#[derive(Debug)]
pub struct VacuumPopulation {
    pub rows: u64,
    pub pages: u32,
    pub visible: u32,
}

impl VacuumHeap<'_> {
    /// Return the live row count and page visibility from the same snapshot.
    pub fn collect(
        mut self,
        documents: Arc<dyn DocumentStore>,
        cleanup: IndexCleanup,
        indexes: impl FnOnce() -> StorageBackendResult<Arc<PhysicalIndexDefinitions>>,
        progress: Option<(&dyn VacuumProgress, i64)>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<VacuumPopulation> {
        let sample = progress.map(|(observer, blocks)| RelationProgress {
            observer,
            blocks,
            child: None,
        });
        let progress = progress.map(|(observer, _)| observer);
        let definitions = (self.directory.is_some() || cleanup != IndexCleanup::Off)
            .then(indexes)
            .transpose()?;
        let versions = self.versions.take();
        let mut dead =
            self.directory
                .zip(definitions.as_deref())
                .map(|(directory, definitions)| {
                    DeadItems::new(&self, directory, definitions, cleanup, progress, reads)
                });
        let mut consume = |page: &[(
            uqa_storage::TupleLocation,
            uqa_storage::mvcc::TupleVersionRecord,
        )]| {
            if let Some(dead) = &mut dead {
                dead.visit(page)?;
            }
            Ok(())
        };
        let rows = RelationScan {
            store: documents,
            sample,
        }
        .count_heap_rows(
            reads,
            versions,
            self.directory
                .map(|_| &mut consume as &mut super::scan::HeapBatch<'_>),
        )
        .map_err(|error| StorageBackendError::backend("VACUUM heap scan", error))?;
        let (bulk_deleted, visible) = dead
            .map(|items| items.finish(rows))
            .transpose()?
            .unwrap_or_default();
        let heap_reclaimed = if let Some(backend) = self.backend {
            // Prune during the first heap pass. A second heap pass consumes dead
            // item identifiers after an index bulk deletion.
            backend
                .reclaim_relation_versions(
                    self.name,
                    self.namespace,
                    RelationVersionRange::Documents,
                    reads,
                )?
                .is_some()
        } else {
            true
        };
        if let Some(progress) = progress.filter(|_| heap_reclaimed) {
            progress.heap_reclaimed();
        }
        if let Some(definitions) = definitions
            .as_deref()
            .filter(|_| cleanup != IndexCleanup::Off)
        {
            self.visit_indexes(
                definitions,
                Phase::CleanUpIndexes,
                bulk_deleted,
                progress,
                reads,
            )?;
        }
        reads.check()?;
        if let Some(progress) = progress {
            progress.phase(Phase::FinalCleanup, 0);
        }
        let pages = u32::try_from(self.blocks)
            .map_err(|error| StorageBackendError::backend("VACUUM heap pages", error))?;
        Ok(VacuumPopulation {
            rows,
            pages,
            visible,
        })
    }

    fn visit_indexes(
        &self,
        definitions: &PhysicalIndexDefinitions,
        phase: Phase,
        bulk_deleted: bool,
        progress: Option<&dyn VacuumProgress>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let indexes = definitions.local_indexes(self.name);
        let mut fields = self
            .backend
            .map(|backend| backend.btree_index_fields(self.name))
            .transpose()?
            .unwrap_or_default();
        fields.sort_unstable();
        let mut cleaned = BudgetedHashSet::new(reads.memory());
        let reclaim = |field: &ValueIndexKey| -> StorageBackendResult<()> {
            reads.check()?;
            if let Some(backend) = self.backend {
                backend.reclaim_relation_versions(
                    self.name,
                    self.namespace,
                    RelationVersionRange::BTreeEntries(field),
                    reads,
                )?;
            }
            Ok(())
        };
        if let Some(progress) = progress {
            let count = i64::try_from(indexes.clone().count())
                .map_err(|error| StorageBackendError::backend("VACUUM index count", error))?;
            if count > 0 {
                progress.phase(phase, count);
            }
        }
        for index in indexes {
            reads.check()?;
            if !fields.is_empty() {
                for field in index.value_fields(self.columns) {
                    if let Ok(slot) = fields.binary_search(&field) {
                        if cleaned.insert(slot)? && !bulk_deleted {
                            reclaim(&fields[slot])?;
                        }
                    }
                }
            }
            if let Some(progress) = progress {
                progress.index_cleaned();
            }
        }
        // Final cleanup also visits provider accelerators without an SQL index declaration.
        if phase == Phase::CleanUpIndexes {
            for (slot, field) in fields.iter().enumerate() {
                if !cleaned.contains(&slot) {
                    reclaim(field)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
