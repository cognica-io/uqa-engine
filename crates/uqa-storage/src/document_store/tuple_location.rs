//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A relation-local address retained with a stored tuple version.

use std::num::NonZeroU64;
use uqa_core::TupleLocation;

use super::identifiers::DocumentIdNamespace;
use crate::mvcc::{IdentifierAllocator, IdentifierRequest};
use crate::{CatalogFacade, StorageBackendError, StorageBackendResult};

const SERIALIZED_TUPLE_PREFIX: &str = "uqa.storage.tuple_end.v1:";
const ID_HEX_DIGITS: usize = std::mem::size_of::<u128>() * 2;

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
    pub(crate) fn metadata_key(self, family: &str) -> String {
        format!(
            "{family}{:0width$x}:{:0width$x}",
            u128::from_be_bytes(self.object),
            u128::from_be_bytes(self.generation),
            width = ID_HEX_DIGITS,
        )
    }

    fn serialized_tuple_key(self) -> String {
        self.metadata_key(SERIALIZED_TUPLE_PREFIX)
    }

    pub fn serialized_tuple_end(
        self,
        catalog: &dyn CatalogFacade,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<TupleLocation>> {
        Ok(self
            .stored_tuple_end(catalog, control)?
            .max(catalog.retained_tuple_mark_end(self, Some(control))?))
    }

    fn stored_tuple_end(
        self,
        catalog: &dyn CatalogFacade,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<TupleLocation>> {
        // The physical limit includes the provider's record encoding. The decoded value is a decimal block and offset.
        let limit = control.memory().limit();
        let key = self.serialized_tuple_key();
        control.check_value_size(key.len(), limit)?;
        let limits = crate::catalog::input::CatalogInputLimits {
            maximum_key_bytes: limit,
            maximum_value_bytes: limit,
        };
        catalog
            .get_metadata_with_control(&key, limits, control)?
            .map(|text| Self::parse_tuple_end(&text))
            .transpose()
    }

    fn parse_tuple_end(text: &str) -> StorageBackendResult<TupleLocation> {
        text.split_once(',')
            .and_then(|(block, offset)| {
                TupleLocation::new(block.parse().ok()?, offset.parse().ok()?)
            })
            .ok_or_else(|| {
                StorageBackendError::Other("invalid serialized tuple location watermark".into())
            })
    }

    pub(crate) fn decode_metadata_identity(identity: &[u8]) -> Option<Self> {
        let parse_id = |text: &str| {
            if text.len() != ID_HEX_DIGITS || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            u128::from_str_radix(text, 16).ok().map(u128::to_be_bytes)
        };
        std::str::from_utf8(identity)
            .ok()
            .and_then(|text| text.split_once(':'))
            .and_then(|(object, generation)| {
                Some(Self {
                    object: parse_id(object)?,
                    generation: parse_id(generation)?,
                })
            })
    }

    /// Decode an allocation record while importing a serialized catalog. Projected catalog rows and user rows use the same namespace encoding.
    pub fn decode_serialized_tuple_end(
        key: &[u8],
        value: &[u8],
    ) -> StorageBackendResult<Option<(Self, TupleLocation)>> {
        let Some(identity) = key.strip_prefix(SERIALIZED_TUPLE_PREFIX.as_bytes()) else {
            return Ok(None);
        };
        let namespace = Self::decode_metadata_identity(identity).ok_or_else(|| {
            StorageBackendError::Other("invalid serialized tuple allocation namespace".into())
        })?;
        let value = std::str::from_utf8(value)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        Ok(Some((namespace, Self::parse_tuple_end(value)?)))
    }

    pub(super) fn allocate_serialized_tuple(
        self,
        cursor: &mut TupleLocationCursor,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<TupleLocation> {
        let key = self.serialized_tuple_key();
        let persisted = catalog
            .get_metadata(&key)?
            .map(|text| Self::parse_tuple_end(&text))
            .transpose()?;
        let mut next = *cursor;
        let floor = persisted.max(catalog.retained_tuple_mark_end(self, None)?);
        let location = self.next_tuple_candidate(&mut next, floor)?;
        Self::write_tuple_end(catalog, &key, location)?;
        *cursor = next;
        Ok(location)
    }

    /// Choose a physical address above both the session cursor and the observed allocation floor. A deferred writer can reserve this candidate before publishing the row and its floor together.
    pub fn next_tuple_candidate(
        self,
        cursor: &mut TupleLocationCursor,
        floor: Option<TupleLocation>,
    ) -> StorageBackendResult<TupleLocation> {
        let local = (cursor.generation == self.generation)
            .then_some(cursor.last)
            .flatten();
        let mut next = TupleLocationCursor::restored(self.generation, floor.max(local));
        let location = next.allocate(self.generation, None, &[])?;
        *cursor = next;
        Ok(location)
    }

    /// Publish the high-water mark in the row's storage transaction. Rows reserved by different transactions may reach the writer in a different order.
    pub fn publish_tuple_location(
        self,
        catalog: &dyn CatalogFacade,
        location: TupleLocation,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        if self
            .stored_tuple_end(catalog, control)?
            .is_none_or(|end| end < location)
        {
            Self::write_tuple_end(catalog, &self.serialized_tuple_key(), location)?;
        }
        Ok(())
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
    fn serialized_watermark_import_uses_both_storage_identities() {
        let owner = DocumentIdNamespace {
            object: 1u128.to_be_bytes(),
            generation: u128::MAX.to_be_bytes(),
        };
        let key = owner.serialized_tuple_key();
        let location = TupleLocation::new(u32::MAX - 1, TupleLocation::MAX_OFFSET).unwrap();
        let value = format!("{},{}", location.block(), location.offset());
        assert_eq!(
            DocumentIdNamespace::decode_serialized_tuple_end(key.as_bytes(), value.as_bytes())
                .unwrap(),
            Some((owner, location))
        );
        assert_eq!(
            DocumentIdNamespace::decode_serialized_tuple_end(b"unrelated", &[0xff]).unwrap(),
            None
        );
        let malformed = format!("{SERIALIZED_TUPLE_PREFIX}+{:031x}:{:032x}", 1, 2);
        assert!(DocumentIdNamespace::decode_serialized_tuple_end(
            malformed.as_bytes(),
            value.as_bytes()
        )
        .is_err());
        assert!(DocumentIdNamespace::decode_serialized_tuple_end(key.as_bytes(), b"0,0").is_err());
    }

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
