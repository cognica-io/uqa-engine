//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document identity allocation and migration of the legacy per-name watermark.

use std::num::NonZeroU64;

use crate::mvcc::{IdentifierAllocator, IdentifierRequest, ObservedIdentifier};
use crate::{CatalogFacade, KeyValueBatch, StorageBackendError, StorageBackendResult};

pub mod conformance;
pub mod key_mapping;

mod stored;
#[cfg(test)]
mod tests;
pub use stored::load_legacy_document_id_watermark_from;

const LEGACY_KEY_PREFIX: &str = "uqa.table_next_id.v1:";

/// The durable object and storage generation of a table, which name the namespace of its document identities. A claim about a table's identities, such as that one was never used, holds for the namespace its watermark was read in and for no other.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct DocumentIdNamespace {
    pub object: [u8; 16],
    pub generation: [u8; 16],
}

/// A document namespace follows a table's durable object and storage generation through renames. A missing durable allocator retains the caller's serialized in-memory watermark contract.
pub struct DocumentIdAllocator<'a> {
    durable: Option<&'a dyn IdentifierAllocator>,
    namespace: DocumentIdNamespace,
}

impl<'a> DocumentIdAllocator<'a> {
    pub fn new(
        durable: Option<&'a dyn IdentifierAllocator>,
        object: [u8; 16],
        generation: [u8; 16],
    ) -> StorageBackendResult<Self> {
        if durable.is_some() {
            validate_identity(object, generation)?;
        }
        let namespace = DocumentIdNamespace { object, generation };
        Ok(Self { durable, namespace })
    }

    /// Ordinary identifiers and tuple versions have distinct durable namespaces even if a document uses every bit of its identity.
    pub fn allocate_tuple_location(
        &self,
        cursor: &mut super::TupleLocationCursor,
        serialized_catalog: Option<&dyn CatalogFacade>,
    ) -> StorageBackendResult<super::TupleLocation> {
        let owner = self.namespace;
        if let Some(catalog) = serialized_catalog {
            return owner.allocate_serialized_tuple(cursor, catalog);
        }
        cursor.allocate(
            owner.generation,
            self.durable,
            &owner.tuple_block_namespace(),
        )
    }

    /// Greatest address covered by this allocator. A durable reservation covers an entire block, while serialized and memory writers record the last individual slot.
    pub fn tuple_location_end(
        &self,
        cursor: super::TupleLocationCursor,
        serialized_catalog: Option<&dyn CatalogFacade>,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<super::TupleLocation>> {
        control.check()?;
        if let Some(catalog) = serialized_catalog {
            return self.namespace.serialized_tuple_end(catalog, control);
        }
        let Some(durable) = self.durable else {
            return Ok((cursor.generation() == self.namespace.generation)
                .then_some(cursor.last())
                .flatten());
        };
        durable
            .identifier_watermark(&self.namespace.tuple_block_namespace())?
            .map(|block| {
                u32::try_from(block)
                    .ok()
                    .and_then(|block| {
                        super::TupleLocation::new(block, super::TupleLocation::MAX_OFFSET)
                    })
                    .ok_or_else(|| {
                        StorageBackendError::Other("invalid reserved tuple block".into())
                    })
            })
            .transpose()
    }

    pub fn is_durable(&self) -> bool {
        self.durable.is_some()
    }

    /// Read the allocation floor without reserving or observing an identity. Legacy metadata can already have moved into the durable namespace, so a reconstructed shared owner must include that namespace even when its local counter only reflects surviving documents.
    pub fn next_id_floor(&self, local: u128) -> StorageBackendResult<u128> {
        watermark_identity(local)?;
        let durable = self
            .durable
            .map(|allocator| {
                allocator.identifier_watermark(&self.namespace.encoded(b"document\x01"))
            })
            .transpose()?
            .flatten();
        Ok(durable.map_or(local, |watermark| local.max(u128::from(watermark) + 1)))
    }

    /// Reserve one identity at or above the restored local floor. The local cache changes only after successful durable reservation; private rollback cannot reclaim a returned identity.
    pub fn allocate(&self, next: &mut u128) -> StorageBackendResult<u64> {
        let minimum = u64::try_from(*next)
            .map_err(|_| StorageBackendError::Other("document id space is exhausted".into()))?;
        let id = match self.durable {
            Some(allocator) => allocator
                .allocate_identifiers(
                    &self.namespace.encoded(b"document\x01"),
                    IdentifierRequest::Reserve {
                        minimum,
                        maximum: u64::MAX,
                        count: NonZeroU64::MIN,
                    },
                )?
                .watermark(),
            None => minimum,
        };
        *next = u128::from(id) + 1;
        Ok(id)
    }

    /// Advance the local floor past a supplied document identity. The row's own write observes the identity durably in the batch that publishes it ([`observe_document_id`]), so a supplied identity costs no separate durable transaction; a reservation reads the durable watermark itself, so the local floor need not include other sessions' reservations. The restored floor is retained so deleting older rows cannot make their identities available again.
    pub fn observe(next: &mut u128, id: u64) -> StorageBackendResult<()> {
        watermark_identity(*next)?;
        *next = (*next).max(u128::from(id) + 1);
        Ok(())
    }

    /// Observe a supplied document identity durably now, ahead of the rows that will observe it when they are written. A statement that supplies ascending identities observes the greatest one this way, which covers the observation of each row. The answer tells which identities no document of this table ever had; a table without a durable allocator cannot tell.
    pub fn observe_durably(&self, id: u64) -> StorageBackendResult<ObservedIdentifier> {
        match self.durable {
            Some(allocator) => {
                allocator.observe_identifier(&self.namespace.encoded(b"document\x01"), id)
            }
            None => Ok(ObservedIdentifier::Covered),
        }
    }

    /// Seed existing data and legacy reservations before exposing a migrated table to new sessions. The one-past-last representation preserves the exhausted full-width domain.
    pub fn synchronize(&self, next: &mut u128) -> StorageBackendResult<()> {
        let observed = watermark_identity(*next)?;
        if let Some(allocator) = self.durable {
            let allocated = allocator.allocate_identifiers(
                &self.namespace.encoded(b"document\x01"),
                IdentifierRequest::Observe(observed),
            )?;
            *next = u128::from(allocated.watermark()) + 1;
        }
        Ok(())
    }

    /// Persist the restored/allocation floor. Durable allocators retire the legacy name-bound value in the catalog transaction after seeding its independent namespace; serialized backends retain that legacy format.
    pub fn persist(
        &self,
        catalog: &dyn CatalogFacade,
        table: &str,
        next: &mut u128,
    ) -> StorageBackendResult<()> {
        self.synchronize(next)?;
        let key = legacy_document_id_metadata_key(table);
        if self.is_durable() {
            if catalog
                .get_metadata(&key)?
                .is_some_and(|value| !value.is_empty())
            {
                catalog.set_metadata(&key, "")?;
            }
            Ok(())
        } else {
            catalog.set_metadata(&key, &next.to_string())
        }
    }
}

/// The last identity a one-past-last local floor covers; a floor outside `1..=u64::MAX + 1` is invalid.
fn watermark_identity(next: u128) -> StorageBackendResult<u64> {
    next.checked_sub(1)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| StorageBackendError::Other("invalid document id watermark".into()))
}

/// Include a supplied identity in the batch evaluated by its document owner. The batch makes the observation durable before its rows can be published, without reentering the selected storage session.
pub fn observe_document_id(
    batch: &mut dyn KeyValueBatch,
    object: [u8; 16],
    generation: [u8; 16],
    id: u64,
) -> StorageBackendResult<()> {
    validate_identity(object, generation)?;
    batch.observe_identifier(&document_namespace(object, generation), id)
}

/// Preserve already reserved document identities when table data adopts a different object or storage generation. Observations happen before the evaluated rows are published and survive private rollback.
pub fn inherit_document_ids(
    batch: &mut dyn KeyValueBatch,
    from: ([u8; 16], [u8; 16]),
    to: ([u8; 16], [u8; 16]),
) -> StorageBackendResult<()> {
    validate_identity(from.0, from.1)?;
    validate_identity(to.0, to.1)?;
    let source = document_namespace(from.0, from.1);
    let target = document_namespace(to.0, to.1);
    batch.inherit_identifiers(&source, &target)?;
    batch.inherit_identifiers(
        &DocumentIdNamespace::from(from).tuple_block_namespace(),
        &DocumentIdNamespace::from(to).tuple_block_namespace(),
    )
}

/// Publishing a supplied version address retains its block when the data moves to a new owner or originates outside an engine reservation.
pub fn observe_tuple_location(
    batch: &mut dyn KeyValueBatch,
    object: [u8; 16],
    generation: [u8; 16],
    location: super::TupleLocation,
) -> StorageBackendResult<()> {
    validate_identity(object, generation)?;
    batch.observe_identifier(
        &DocumentIdNamespace { object, generation }.tuple_block_namespace(),
        u64::from(location.block()),
    )
}

impl From<([u8; 16], [u8; 16])> for DocumentIdNamespace {
    fn from((object, generation): ([u8; 16], [u8; 16])) -> Self {
        Self { object, generation }
    }
}

fn validate_identity(object: [u8; 16], generation: [u8; 16]) -> StorageBackendResult<()> {
    if object == [0; 16] || generation == [0; 16] {
        return Err(StorageBackendError::Other(
            "document allocation requires nonzero table and storage identities".into(),
        ));
    }
    Ok(())
}

impl DocumentIdNamespace {
    /// Durable identifier namespace for this generation's physical tuple blocks.
    pub fn tuple_block_namespace(self) -> [u8; 41] {
        self.encoded(b"tuplepos\x01")
    }

    fn encoded(self, domain: &[u8; 9]) -> [u8; 41] {
        let mut namespace = [0; 41];
        namespace[..9].copy_from_slice(domain);
        namespace[9..25].copy_from_slice(&self.object);
        namespace[25..].copy_from_slice(&self.generation);
        namespace
    }
}

fn document_namespace(object: [u8; 16], generation: [u8; 16]) -> [u8; 41] {
    DocumentIdNamespace { object, generation }.encoded(b"document\x01")
}

pub fn legacy_document_id_metadata_key(table: &str) -> String {
    format!("{LEGACY_KEY_PREFIX}{table}")
}

/// Combine visible rows with a persisted or retained reservation floor without losing the full-width exhaustion sentinel.
pub fn restored_document_id_watermark(maximum: u64, reserved_next: Option<u128>) -> u128 {
    reserved_next.unwrap_or(1).max(u128::from(maximum) + 1)
}

pub fn load_legacy_document_id_watermark(
    catalog: &dyn CatalogFacade,
    table: &str,
) -> StorageBackendResult<Option<u128>> {
    let Some(value) = catalog.get_metadata(&legacy_document_id_metadata_key(table))? else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(None);
    }
    value.parse::<u128>().map(Some).map_err(|error| {
        StorageBackendError::Other(format!(
            "invalid persisted next id for table `{table}`: {error}"
        ))
    })
}
