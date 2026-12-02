//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A relation-local address retained with a stored tuple version.

use std::num::{NonZeroU16, NonZeroU64};

use super::identifiers::DocumentIdNamespace;
use crate::mvcc::{IdentifierAllocator, IdentifierRequest};
use crate::{CatalogFacade, StorageBackendError, StorageBackendResult};

/// A zero-based block and a one-based item offset. The all-ones block number is reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TupleLocation {
    block: u32,
    offset: NonZeroU16,
}

impl TupleLocation {
    /// Offsets fit the positive range of the SQL smallint used for tuple locks.
    pub const MAX_OFFSET: u16 = i16::MAX as u16;

    #[must_use]
    pub fn new(block: u32, offset: u16) -> Option<Self> {
        if block == u32::MAX || offset > Self::MAX_OFFSET {
            return None;
        }
        Some(Self {
            block,
            offset: NonZeroU16::new(offset)?,
        })
    }

    #[must_use]
    pub const fn block(self) -> u32 {
        self.block
    }

    #[must_use]
    pub const fn offset(self) -> u16 {
        self.offset.get()
    }

    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 6] {
        let block = self.block.to_le_bytes();
        let offset = self.offset.get().to_le_bytes();
        [block[0], block[1], block[2], block[3], offset[0], offset[1]]
    }

    #[must_use]
    pub fn from_le_bytes(bytes: [u8; 6]) -> Option<Self> {
        Self::new(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            u16::from_le_bytes([bytes[4], bytes[5]]),
        )
    }
}

/// A table generation's current tuple block. Durable sessions reserve different blocks, so allocating another slot in an owned block needs no storage transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TupleLocationCursor {
    generation: [u8; 16],
    last: Option<TupleLocation>,
}

impl TupleLocationCursor {
    #[must_use]
    pub const fn restored(generation: [u8; 16], last: Option<TupleLocation>) -> Self {
        Self { generation, last }
    }

    #[must_use]
    pub const fn last(self) -> Option<TupleLocation> {
        self.last
    }

    #[must_use]
    pub const fn generation(self) -> [u8; 16] {
        self.generation
    }

    /// Adopt a row from a predecessor image. The caller starts above every recorded address and supplies missing rows in ascending document identity order.
    pub fn restore_metadata(
        &mut self,
        metadata: super::DocumentMetadata,
    ) -> StorageBackendResult<super::DocumentMetadata> {
        if let Some(location) = metadata.tuple_location() {
            self.last = self.last.max(Some(location));
            return Ok(metadata);
        }
        let location = self.allocate(self.generation, None, &[])?;
        Ok(metadata.with_tuple_location(location))
    }

    pub(super) fn allocate(
        &mut self,
        generation: [u8; 16],
        durable: Option<&dyn IdentifierAllocator>,
        namespace: &[u8],
    ) -> StorageBackendResult<TupleLocation> {
        let previous = (self.generation == generation)
            .then_some(self.last)
            .flatten();
        let location = match previous {
            Some(last) if last.offset() < TupleLocation::MAX_OFFSET => {
                TupleLocation::new(last.block(), last.offset() + 1)
            }
            _ => {
                let minimum = previous.map_or(0, |last| u64::from(last.block()) + 1);
                let block = if let Some(durable) = durable {
                    durable
                        .allocate_identifiers(
                            namespace,
                            IdentifierRequest::Reserve {
                                minimum,
                                maximum: u64::from(u32::MAX - 1),
                                count: NonZeroU64::MIN,
                            },
                        )?
                        .watermark()
                } else {
                    minimum
                };
                u32::try_from(block)
                    .ok()
                    .and_then(|block| TupleLocation::new(block, 1))
            }
        }
        .ok_or_else(|| StorageBackendError::Other("tuple location space is exhausted".into()))?;
        *self = Self::restored(generation, Some(location));
        Ok(location)
    }
}

/// A provider-serialized writer keeps its position in the same catalog transaction as the new document version. Reopening the database or making a new session cannot reissue a live or committed location.
impl DocumentIdNamespace {
    fn serialized_tuple_key(self) -> String {
        format!(
            "uqa.storage.tuple_end.v1:{:032x}:{:032x}",
            u128::from_be_bytes(self.object),
            u128::from_be_bytes(self.generation)
        )
    }

    pub(super) fn allocate_serialized_tuple(
        self,
        cursor: &mut TupleLocationCursor,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<TupleLocation> {
        let key = self.serialized_tuple_key();
        let persisted = catalog
            .get_metadata(&key)?
            .map(|text| {
                let location = text.split_once(',').and_then(|(block, offset)| {
                    TupleLocation::new(block.parse().ok()?, offset.parse().ok()?)
                });
                location.ok_or_else(|| {
                    StorageBackendError::Other("invalid serialized tuple location watermark".into())
                })
            })
            .transpose()?;
        let local = (cursor.generation == self.generation)
            .then_some(cursor.last)
            .flatten();
        let mut next = TupleLocationCursor::restored(self.generation, persisted.max(local));
        let location = next.allocate(self.generation, None, &[])?;
        Self::write_tuple_end(catalog, &key, location)?;
        *cursor = next;
        Ok(location)
    }

    fn write_tuple_end(
        catalog: &dyn CatalogFacade,
        key: &str,
        location: TupleLocation,
    ) -> StorageBackendResult<()> {
        catalog.set_metadata(key, &format!("{},{}", location.block(), location.offset()))
    }

    /// Seed a predecessor table's allocation floor in the migration transaction.
    pub fn seed_serialized_tuple_end(
        self,
        catalog: &dyn CatalogFacade,
        location: TupleLocation,
    ) -> StorageBackendResult<()> {
        Self::write_tuple_end(catalog, &self.serialized_tuple_key(), location)
    }

    /// Remove the retired generation's floor in the same transaction as DROP or TRUNCATE.
    pub fn retire_serialized_tuple_end(
        self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        catalog.delete_metadata(&self.serialized_tuple_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_store::identifiers::DocumentIdAllocator;

    #[test]
    fn tuple_blocks_keep_their_last_usable_offset_and_never_wrap() {
        let generation = [2; 16];
        let allocator = DocumentIdAllocator::new(None, [1; 16], generation).unwrap();
        let mut cursor = TupleLocationCursor::restored(
            generation,
            TupleLocation::new(0, TupleLocation::MAX_OFFSET - 1),
        );
        assert_eq!(
            allocator
                .allocate_tuple_location(&mut cursor, None)
                .unwrap(),
            TupleLocation::new(0, TupleLocation::MAX_OFFSET).unwrap()
        );
        assert_eq!(
            allocator
                .allocate_tuple_location(&mut cursor, None)
                .unwrap(),
            TupleLocation::new(1, 1).unwrap()
        );
        let last = TupleLocation::new(u32::MAX - 1, TupleLocation::MAX_OFFSET);
        let mut cursor = TupleLocationCursor::restored(generation, last);
        assert!(allocator
            .allocate_tuple_location(&mut cursor, None)
            .is_err());
        assert_eq!(cursor.last(), last);
        assert!(TupleLocation::new(u32::MAX, 1).is_none());
        assert!(TupleLocation::new(1, 0).is_none());
        assert!(TupleLocation::new(1, TupleLocation::MAX_OFFSET + 1).is_none());
    }
}
