//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore declared catalog row versions before a database becomes visible.

use super::{RelationCatalogHeaps, RelationTupleAllocator, RelationTupleKind};
use std::borrow::Cow;
use uqa_core::TupleLocation;
use uqa_sql::{ast::ColumnDef, catalog::relation_attributes::DroppedAttribute};
use uqa_storage::{catalog::RelationCatalogPositions, StorageBackendError, StorageBackendResult};

pub struct ImageRelationPositions {
    pub source: RelationCatalogPositions,
    pub heaps: RelationCatalogHeaps,
}

impl ImageRelationPositions {
    pub fn new(source: RelationCatalogPositions) -> Self {
        Self {
            source,
            heaps: RelationCatalogHeaps::new(source),
        }
    }
}

pub fn stored_attribute_names<'a>(
    columns: &'a [ColumnDef],
    dropped: &'a [DroppedAttribute],
) -> impl Iterator<Item = Cow<'a, str>> {
    columns
        .iter()
        .map(|column| Cow::Borrowed(column.name.as_str()))
        .chain(dropped.iter().map(|slot| Cow::Owned(slot.name())))
}

/// Current records preserve their assigned addresses. Predecessor images allocate their missing rows from the same destination heaps as ordinary writers.
pub fn restore_address(
    kind: RelationTupleKind,
    address: Option<TupleLocation>,
    allocator: &dyn RelationTupleAllocator,
    source: Option<RelationCatalogPositions>,
) -> StorageBackendResult<TupleLocation> {
    let end = source.and_then(|ends| match kind {
        RelationTupleKind::Relation => ends.relation,
        RelationTupleKind::Attribute => ends.attribute,
    });
    match address {
        Some(address) if address.block() == 0 || (source.is_some() && Some(address) > end) => Err(
            StorageBackendError::Other("catalog tuple location outside the source heap".into()),
        ),
        Some(address) => Ok(address),
        None if end.is_some() => Err(StorageBackendError::Other(
            "missing catalog tuple location in a captured heap".into(),
        )),
        None => allocator.allocate_relation_tuple(kind),
    }
}

impl ImageRelationPositions {
    pub fn place(
        &self,
        kind: RelationTupleKind,
        address: Option<TupleLocation>,
    ) -> Result<TupleLocation, uqa_sql::SQLError> {
        restore_address(kind, address, &self.heaps, Some(self.source))
            .map_err(|e| crate::storage_errors::storage_error("restore catalog tuple location", &e))
    }
}
