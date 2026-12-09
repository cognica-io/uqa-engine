//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan and prune the admitted heap and its indexes for an ordinary VACUUM.

use super::scan::{RelationProgress, RelationScan, ScanProgress};
use std::sync::Arc;
use uqa_sql::{catalog::backend_progress::vacuum::Phase, maintenance::IndexCleanup};
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace, read_control::StorageReadControl,
    DocumentStore, PersistentStorageBackend, RelationVersionRange, StorageBackendError,
    StorageBackendResult,
};

pub trait VacuumProgress: ScanProgress {
    fn phase(&self, phase: Phase);
    fn heap_reclaimed(&self);
}

pub struct VacuumHeap<'a> {
    pub name: &'a str,
    pub namespace: DocumentIdNamespace,
    pub documents: Arc<dyn DocumentStore>,
    pub backend: Option<&'a dyn PersistentStorageBackend>,
}

impl VacuumHeap<'_> {
    /// Return the live row count for the final statistics publication.
    pub fn collect(
        self,
        cleanup: IndexCleanup,
        progress: Option<(&dyn VacuumProgress, i64)>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        let sample = progress.map(|(observer, blocks)| RelationProgress {
            observer,
            blocks,
            child: None,
        });
        let rows = RelationScan {
            store: self.documents,
            sample,
        }
        .count_rows(reads)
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
        if let Some(backend) = self.backend.filter(|_| cleanup != IndexCleanup::Off) {
            let fields = backend.btree_index_fields(self.name)?;
            if let Some(progress) = progress.filter(|_| !fields.is_empty()) {
                progress.phase(Phase::CleanUpIndexes);
            }
            for field in &fields {
                backend.reclaim_relation_versions(
                    self.name,
                    self.namespace,
                    RelationVersionRange::BTreeEntries(field),
                    reads,
                )?;
            }
        }
        if let Some(progress) = progress {
            progress.phase(Phase::FinalCleanup);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
