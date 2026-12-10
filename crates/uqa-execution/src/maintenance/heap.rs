//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan and prune the admitted heap and its indexes for an ordinary VACUUM.

use super::scan::{RelationProgress, RelationScan, ScanProgress};
use crate::catalog::index::physical::PhysicalIndexDefinitions;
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

pub trait VacuumProgress: ScanProgress {
    fn phase(&self, phase: Phase, indexes: i64);
    fn index_cleaned(&self);
    fn heap_reclaimed(&self);
}

pub struct VacuumHeap<'a> {
    pub name: &'a str,
    pub namespace: DocumentIdNamespace,
    pub backend: Option<&'a dyn PersistentStorageBackend>,
    pub versions: Option<&'a dyn uqa_storage::mvcc::TupleVersionDirectory>,
    pub columns: &'a [ColumnDef],
}

impl VacuumHeap<'_> {
    /// Return the live row count for the final statistics publication.
    pub fn collect(
        &self,
        documents: Arc<dyn DocumentStore>,
        cleanup: IndexCleanup,
        indexes: impl FnOnce() -> StorageBackendResult<Arc<PhysicalIndexDefinitions>>,
        progress: Option<(&dyn VacuumProgress, i64)>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        let sample = progress.map(|(observer, blocks)| RelationProgress {
            observer,
            blocks,
            child: None,
        });
        let rows = RelationScan {
            store: documents,
            sample,
        }
        .count_heap_rows(
            reads,
            self.versions.map(|directory| (self.namespace, directory)),
        )
        .map_err(|error| StorageBackendError::backend("VACUUM heap scan", error))?;

        let progress = progress.map(|(observer, _)| observer);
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
        if cleanup != IndexCleanup::Off {
            self.cleanup_indexes(indexes()?.as_ref(), progress, reads)?;
        }
        reads.check()?;
        if let Some(progress) = progress {
            progress.phase(Phase::FinalCleanup, 0);
        }
        Ok(rows)
    }

    fn cleanup_indexes(
        &self,
        definitions: &PhysicalIndexDefinitions,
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
                progress.phase(Phase::CleanUpIndexes, count);
            }
        }
        for index in indexes {
            reads.check()?;
            if !fields.is_empty() {
                for field in index.value_fields(self.columns) {
                    if let Ok(slot) = fields.binary_search(&field) {
                        if cleaned.insert(slot)? {
                            reclaim(&fields[slot])?;
                        }
                    }
                }
            }
            if let Some(progress) = progress {
                progress.index_cleaned();
            }
        }
        // A provider can retain accelerators without a SQL index declaration.
        for (slot, field) in fields.iter().enumerate() {
            if !cleaned.contains(&slot) {
                reclaim(field)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
