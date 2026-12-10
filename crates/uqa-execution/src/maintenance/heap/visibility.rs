//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row visibility and retirement records at the same committed cut as a physical heap scan.

use std::sync::Arc;
use uqa_core::memory::{Budgeted, BudgetedHashSet};
use uqa_storage::{
    mvcc::{CapturedHeapRetirements, HeapRetirementKeys, TupleVersionRecord},
    read_control::StorageReadControl,
    CatalogFacade, DocumentMetadata, DocumentStore, StorageBackendResult, TupleLocation,
};

pub enum HeapRetirementView {
    Memory(Budgeted<CapturedHeapRetirements>),
    Catalog {
        keys: HeapRetirementKeys,
        history: Option<uqa_storage::mvcc::DatabaseId>,
        catalog: Arc<dyn CatalogFacade>,
    },
}

pub struct HeapVisibility {
    pub documents: Arc<dyn DocumentStore>,
    pub retirements: HeapRetirementView,
    pub horizon: crate::row_locks::HeapRemovalHorizon,
    pub running: BudgetedHashSet<u32>,
}

impl HeapVisibility {
    /// An installed version can be absent from the committed rows while its transaction is running, after a committed retirement, or after rollback. Rollback is immediately removable. A committed retirement must precede the oldest protected transaction or snapshot.
    pub(super) fn removable(
        &self,
        location: TupleLocation,
        record: TupleVersionRecord,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let Some(origin) = record.origin() else {
            return Ok(false);
        };
        if self
            .documents
            .get_metadata(origin.document)?
            .and_then(DocumentMetadata::tuple_location)
            == Some(location)
        {
            return Ok(false);
        }
        let retired = match &self.retirements {
            HeapRetirementView::Memory(root) => root.get(&location).copied(),
            HeapRetirementView::Catalog {
                keys,
                history,
                catalog,
            } => keys.read(catalog.as_ref(), location, *history, reads)?,
        };
        Ok(match retired {
            Some(uqa_storage::mvcc::HeapRetirement::Restored(_)) => true,
            Some(uqa_storage::mvcc::HeapRetirement::Current(xid)) => self.horizon.permits(xid),
            None => origin
                .xmin
                .is_some_and(|xmin| !self.running.contains(&xmin)),
        })
    }
}
