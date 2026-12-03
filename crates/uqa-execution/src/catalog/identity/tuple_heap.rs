//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-local allocation of projected catalog row versions.

use parking_lot::Mutex;
use uqa_sql::catalog::{SystemRelation, VirtualRelation};
use uqa_storage::{
    catalog::RelationCatalogPositions,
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
        Self {
            cursor: Mutex::new(catalog_cursor(relation, last)),
        }
    }

    pub fn allocate(
        &self,
        durable: Option<&dyn IdentifierAllocator>,
        serialized: Option<&dyn CatalogFacade>,
    ) -> StorageBackendResult<TupleLocation> {
        allocate(&mut self.cursor.lock(), durable, serialized)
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

fn catalog_cursor(relation: SystemRelation, last: Option<TupleLocation>) -> TupleLocationCursor {
    let bootstrap_end =
        TupleLocation::new(0, TupleLocation::MAX_OFFSET).expect("valid bootstrap block");
    TupleLocationCursor::restored(relation.object_id(), Some(last.unwrap_or(bootstrap_end)))
}

fn allocate(
    cursor: &mut TupleLocationCursor,
    durable: Option<&dyn IdentifierAllocator>,
    serialized: Option<&dyn CatalogFacade>,
) -> StorageBackendResult<TupleLocation> {
    let object = cursor.generation();
    DocumentIdAllocator::new(durable, object, object)?.allocate_tuple_location(cursor, serialized)
}

pub use uqa_core::catalog_acl::RelationTupleKind;

pub trait RelationTupleAllocator {
    fn allocate_relation_tuple(
        &self,
        kind: RelationTupleKind,
    ) -> StorageBackendResult<TupleLocation>;
}

/// Place newly declared attributes in an unpublished authority candidate. Existing slots belong to predecessor rows and keep their addresses.
pub fn place_declared_attributes<'a>(
    locations: &mut uqa_core::catalog_acl::RelationTupleLocations,
    names: impl IntoIterator<Item = &'a str>,
    allocator: &dyn RelationTupleAllocator,
) -> StorageBackendResult<bool> {
    let mut changed = false;
    for name in names {
        if !locations.columns.contains_key(name) {
            let place = allocator.allocate_relation_tuple(RelationTupleKind::Attribute)?;
            locations.columns.insert(name.to_owned(), place);
            changed = true;
        }
    }
    Ok(changed)
}

/// The two catalog heaps that a relation declaration or a column ACL can write. Capture both allocation floors with the same table generation.
pub struct RelationCatalogHeaps {
    cursors: Mutex<RelationCatalogPositions<TupleLocationCursor>>,
}

impl RelationCatalogHeaps {
    pub fn new(positions: RelationCatalogPositions) -> Self {
        Self {
            cursors: Mutex::new(RelationCatalogPositions {
                relation: catalog_cursor(
                    SystemRelation::Projected(VirtualRelation::PgClass),
                    positions.relation,
                ),
                attribute: catalog_cursor(
                    SystemRelation::Projected(VirtualRelation::PgAttribute),
                    positions.attribute,
                ),
            }),
        }
    }

    pub fn allocate(
        &self,
        kind: RelationTupleKind,
        durable: Option<&dyn IdentifierAllocator>,
        serialized: Option<&dyn CatalogFacade>,
    ) -> StorageBackendResult<TupleLocation> {
        let mut cursors = self.cursors.lock();
        let cursor = match kind {
            RelationTupleKind::Relation => &mut cursors.relation,
            RelationTupleKind::Attribute => &mut cursors.attribute,
        };
        allocate(cursor, durable, serialized)
    }

    pub fn capture_with<T>(
        &self,
        control: &StorageReadControl,
        capture: impl FnOnce() -> StorageBackendResult<T>,
    ) -> StorageBackendResult<(T, CapturedMemoryValue<RelationCatalogPositions>)> {
        super::capture::capture_position(&self.cursors, control, Self::ends, capture)
    }

    /// Read the bounds of a staged image from the same allocation namespaces used by its writers.
    pub fn allocation_ends(
        &self,
        durable: Option<&dyn IdentifierAllocator>,
        serialized: Option<&dyn CatalogFacade>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<RelationCatalogPositions> {
        let cursors = *self.cursors.lock();
        let end = |cursor: TupleLocationCursor| -> StorageBackendResult<Option<TupleLocation>> {
            let object = cursor.generation();
            Ok(DocumentIdAllocator::new(durable, object, object)?
                .tuple_location_end(cursor, serialized, control)?
                .filter(|location| location.block() != 0))
        };
        Ok(RelationCatalogPositions {
            relation: end(cursors.relation)?,
            attribute: end(cursors.attribute)?,
        })
    }

    fn ends(cursors: &RelationCatalogPositions<TupleLocationCursor>) -> RelationCatalogPositions {
        RelationCatalogPositions {
            relation: CatalogTupleHeap::dynamic_end(&cursors.relation),
            attribute: CatalogTupleHeap::dynamic_end(&cursors.attribute),
        }
    }
}

impl RelationTupleAllocator for RelationCatalogHeaps {
    fn allocate_relation_tuple(
        &self,
        kind: RelationTupleKind,
    ) -> StorageBackendResult<TupleLocation> {
        self.allocate(kind, None, None)
    }
}
