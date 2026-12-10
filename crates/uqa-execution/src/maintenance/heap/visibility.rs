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
        catalog: Arc<dyn CatalogFacade>,
    },
}

pub struct HeapVisibility {
    pub documents: Arc<dyn DocumentStore>,
    pub retirements: HeapRetirementView,
    pub running: BudgetedHashSet<u32>,
}

impl HeapVisibility {
    /// An installed version can be absent from the committed rows while its transaction is running, after a committed retirement, or after rollback. Only the last case is removable regardless of older readers.
    pub(super) fn aborted_installation(
        &self,
        location: TupleLocation,
        record: TupleVersionRecord,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let Some(origin) = record.origin() else {
            return Ok(false);
        };
        let Some(xmin) = origin.xmin else {
            return Ok(false);
        };
        if self.running.contains(&xmin)
            || self
                .documents
                .get_metadata(origin.document)?
                .and_then(DocumentMetadata::tuple_location)
                == Some(location)
        {
            return Ok(false);
        }
        let retired = match &self.retirements {
            HeapRetirementView::Memory(root) => root.get(&location).copied(),
            HeapRetirementView::Catalog { keys, catalog } => {
                keys.read(catalog.as_ref(), location, reads)?
            }
        };
        Ok(retired.is_none())
    }
}
