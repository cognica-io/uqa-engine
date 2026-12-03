//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-local allocation of projected catalog row versions.

use parking_lot::Mutex;
use uqa_sql::catalog::SystemRelation;
use uqa_storage::{
    document_store::{identifiers::DocumentIdAllocator, TupleLocationCursor},
    memory_capture::CapturedMemoryValue,
    mvcc::IdentifierAllocator,
    read_control::StorageReadControl,
    CatalogFacade, StorageBackendResult, TupleLocation,
};

pub type CapturedTuplePosition = CapturedMemoryValue<Option<TupleLocation>>;

/// Block zero contains the relation's fixed bootstrap rows. Each durable writer reserves its own subsequent block through the same storage allocator as document tuples.
pub struct CatalogTupleHeap {
    cursor: Mutex<TupleLocationCursor>,
}

impl CatalogTupleHeap {
    pub fn new(relation: SystemRelation, last: Option<TupleLocation>) -> Self {
        let bootstrap_end =
            TupleLocation::new(0, TupleLocation::MAX_OFFSET).expect("valid bootstrap block");
        Self {
            cursor: Mutex::new(TupleLocationCursor::restored(
                relation.object_id(),
                Some(last.unwrap_or(bootstrap_end)),
            )),
        }
    }

    pub fn allocate(
        &self,
        durable: Option<&dyn IdentifierAllocator>,
        serialized: Option<&dyn CatalogFacade>,
    ) -> StorageBackendResult<TupleLocation> {
        let mut cursor = self.cursor.lock();
        let object = cursor.generation();
        DocumentIdAllocator::new(durable, object, object)?
            .allocate_tuple_location(&mut cursor, serialized)
    }

    /// Read the floor of an unpublished restore candidate after its final input entry.
    pub fn allocation_end(&self) -> Option<TupleLocation> {
        Self::dynamic_end(&self.cursor.lock())
    }

    fn dynamic_end(cursor: &TupleLocationCursor) -> Option<TupleLocation> {
        cursor.last().filter(|location| location.block() != 0)
    }

    /// Pin the allocation floor while its matching memory data cut is selected, including positions consumed by rows that no longer exist.
    pub fn capture_with<T>(
        &self,
        control: &StorageReadControl,
        capture: impl FnOnce() -> StorageBackendResult<T>,
    ) -> StorageBackendResult<(T, CapturedTuplePosition)> {
        super::capture::capture_position(&self.cursor, control, Self::dynamic_end, capture)
    }
}
