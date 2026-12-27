//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retirements published in the same transaction as the replacement or deletion of the row.

use crate::document_store::identifiers::DocumentIdNamespace;
use crate::{read_control::StorageReadControl, StorageBackendError, StorageBackendResult};
use std::num::NonZeroU32;
use uqa_core::{
    image_io::ImageDecoder,
    memory::{Budgeted, MemoryBudget, RetainedMap, RetainedMapSnapshot},
    TupleLocation,
};

/// The current table generation owns these slots. Savepoints and committed backup cuts retain the root with the documents they select.
#[derive(Clone)]
pub struct HeapRetirements(RetainedMap<TupleLocation, HeapRetirement>);

pub type CapturedHeapRetirements = RetainedMapSnapshot<TupleLocation, HeapRetirement>;

/// The retiring SQL transaction and whether its database history still admits readers. Restore starts a fresh history even when SQL XIDs coincide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapRetirement {
    Current(NonZeroU32),
    Restored(NonZeroU32),
}

impl HeapRetirement {
    pub const fn xid(self) -> NonZeroU32 {
        match self {
            Self::Current(xid) | Self::Restored(xid) => xid,
        }
    }
}

/// Fixed-width addresses in the catalog transaction that publishes the row change.
pub struct HeapRetirementKeys(String);

pub type HeapRetirementLocations<'a> =
    Box<dyn Iterator<Item = StorageBackendResult<TupleLocation>> + 'a>;

impl HeapRetirementKeys {
    /// Catalog records holding transactional evidence for physical heap slots.
    pub const METADATA_PREFIX: &'static str = "uqa.storage.heap_retirement.v1:";
    const HISTORY_DIGITS: usize = 2 * size_of::<u128>();
    const BLOCK_DIGITS: usize = 2 * size_of::<u32>();
    const OFFSET_DIGITS: usize = 2 * size_of::<u16>();

    pub fn for_table(table: DocumentIdNamespace) -> Self {
        let mut prefix = table.metadata_key(Self::METADATA_PREFIX);
        prefix.push(':');
        Self(prefix)
    }

    /// Identify the physical generation of a tuple retirement in a catalog scan.
    pub fn table_for_key(key: &[u8]) -> Option<DocumentIdNamespace> {
        let suffix = key.strip_prefix(Self::METADATA_PREFIX.as_bytes())?;
        let mut fields = suffix.rsplitn(2, |&byte| byte == b':');
        let location = fields.next()?;
        let identity = fields.next()?;
        if location.len() != Self::BLOCK_DIGITS + Self::OFFSET_DIGITS
            || !location.iter().all(u8::is_ascii_hexdigit)
        {
            return None;
        }
        DocumentIdNamespace::decode_metadata_identity(identity)
    }

    pub fn prefix(&self) -> &str {
        &self.0
    }

    pub fn key_bytes(&self) -> usize {
        self.0.len() + Self::BLOCK_DIGITS + Self::OFFSET_DIGITS
    }

    pub(crate) fn key(&self, location: TupleLocation) -> String {
        format!(
            "{}{:0bw$x}{:0ow$x}",
            self.0,
            location.block(),
            location.offset(),
            bw = Self::BLOCK_DIGITS,
            ow = Self::OFFSET_DIGITS
        )
    }

    pub fn location(&self, key: &str) -> StorageBackendResult<TupleLocation> {
        key.strip_prefix(self.prefix())
            .filter(|suffix| suffix.len() == Self::BLOCK_DIGITS + Self::OFFSET_DIGITS)
            .and_then(|suffix| suffix.split_at_checked(Self::BLOCK_DIGITS))
            .and_then(|(block, offset)| {
                TupleLocation::new(
                    u32::from_str_radix(block, 16).ok()?,
                    u16::from_str_radix(offset, 16).ok()?,
                )
            })
            .ok_or_else(|| StorageBackendError::Other("invalid retired heap slot address".into()))
    }

    /// Reclaim only proofs whose physical header has already been pruned. A retained cursor can release its bounded read before each deletion.
    pub fn reclaim(
        &self,
        catalog: &dyn crate::CatalogFacade,
        control: &StorageReadControl,
        mut pruned: impl FnMut(TupleLocation) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<()> {
        for location in catalog.heap_retirement_locations(self, control)? {
            control.check()?;
            let location = location?;
            if pruned(location)? {
                catalog.delete_metadata(&self.key(location))?;
            }
        }
        Ok(())
    }

    pub fn locations(
        &self,
        mut rows: crate::catalog::text_input::CatalogTextInput,
    ) -> HeapRetirementLocations<'_> {
        use crate::catalog::text_input::CatalogTextStep;
        Box::new(std::iter::from_fn(move || loop {
            match rows.advance() {
                Ok(CatalogTextStep::Pending) => (),
                Ok(CatalogTextStep::Row(row)) => return Some(self.location(&row.name)),
                Ok(CatalogTextStep::Complete) => return None,
                Err(error) => return Some(Err(error)),
            }
        }))
    }

    pub fn record(
        &self,
        catalog: &dyn crate::CatalogFacade,
        location: TupleLocation,
        xid: NonZeroU32,
        history: Option<super::DatabaseId>,
    ) -> StorageBackendResult<()> {
        let value = history.map_or_else(
            || xid.to_string(),
            |id| {
                format!(
                    "{:0width$x}/{xid}",
                    u128::from_be_bytes(id.as_bytes()),
                    width = Self::HISTORY_DIGITS
                )
            },
        );
        catalog.set_metadata(&self.key(location), &value)
    }

    pub fn read(
        &self,
        catalog: &dyn crate::CatalogFacade,
        location: TupleLocation,
        history: Option<super::DatabaseId>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<HeapRetirement>> {
        control.check()?;
        let limits = crate::catalog::input::CatalogInputLimits {
            maximum_key_bytes: control.memory().limit(),
            maximum_value_bytes: control.memory().limit(),
        };
        catalog
            .get_metadata_with_control(&self.key(location), limits, control)?
            .map(|text| {
                let error = |error| StorageBackendError::backend("decode heap retirement", error);
                let (owner, xid) = match text.split_once('/') {
                    Some((owner, xid)) if owner.len() == Self::HISTORY_DIGITS => (
                        Some(super::DatabaseId::from_bytes(
                            u128::from_str_radix(owner, 16)
                                .map_err(error)?
                                .to_be_bytes(),
                        )),
                        xid,
                    ),
                    Some(_) => {
                        return Err(StorageBackendError::Other(
                            "invalid heap retirement database identifier".into(),
                        ))
                    }
                    None => (None, text.as_str()),
                };
                let xid = xid.parse::<NonZeroU32>().map_err(error)?;
                Ok(
                    if owner
                        .zip(history)
                        .is_some_and(|(written, current)| written != current)
                    {
                        HeapRetirement::Restored(xid)
                    } else {
                        HeapRetirement::Current(xid)
                    },
                )
            })
            .transpose()
    }
}

impl Default for HeapRetirements {
    fn default() -> Self {
        Self::new(&MemoryBudget::new(usize::MAX))
    }
}

impl HeapRetirements {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self(RetainedMap::new(memory))
    }

    pub fn prepare(
        &mut self,
        location: TupleLocation,
        xid: NonZeroU32,
    ) -> StorageBackendResult<impl FnOnce() + '_> {
        self.prepare_retirement(location, HeapRetirement::Current(xid))
    }

    fn prepare_retirement(
        &mut self,
        location: TupleLocation,
        retirement: HeapRetirement,
    ) -> StorageBackendResult<impl FnOnce() + '_> {
        let insertion = match self.0.get(&location) {
            Some(previous) if *previous == retirement => None,
            Some(_) => {
                return Err(StorageBackendError::Other(
                    "heap slot already has a different retiring transaction".into(),
                ))
            }
            None => Some(self.0.prepare_insert(location, 0)?),
        };
        Ok(move || {
            if let Some(insertion) = insertion {
                insertion.publish(retirement);
            }
        })
    }

    pub fn remove(&mut self, location: TupleLocation) -> StorageBackendResult<()> {
        self.0.remove(&location)?;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn capture(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<CapturedHeapRetirements>> {
        control.check()?;
        Ok(self.0.capture(control.memory())?)
    }

    pub fn into_mutation_budget(self, memory: &MemoryBudget) -> Self {
        Self(self.0.into_mutation_budget(memory))
    }

    pub fn image_input(
        mut self,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<ImageDecoder<Self, StorageBackendError>> {
        Ok(ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            move |mut reader| async move {
                let mut input = reader.input();
                let xid =
                    NonZeroU32::new(u32::from_le_bytes(input.array().await?)).ok_or_else(|| {
                        StorageBackendError::Other(
                            "zero retiring transaction ID in heap image".into(),
                        )
                    })?;
                input.end().await?;
                if self.0.get(&location).is_some() {
                    return Err(StorageBackendError::Other(
                        "duplicate retired heap slot in table image".into(),
                    ));
                }
                self.prepare_retirement(location, HeapRetirement::Restored(xid))?();
                Ok(self)
            },
        )?)
    }
}
