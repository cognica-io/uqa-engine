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
pub struct HeapRetirements(RetainedMap<TupleLocation, NonZeroU32>);

pub type CapturedHeapRetirements = RetainedMapSnapshot<TupleLocation, NonZeroU32>;

/// Fixed-width addresses in the catalog transaction that publishes the row change.
pub struct HeapRetirementKeys(String);

impl HeapRetirementKeys {
    const FAMILY: &'static str = "uqa.storage.heap_retirement.v1:";
    const BLOCK_DIGITS: usize = 2 * size_of::<u32>();
    const OFFSET_DIGITS: usize = 2 * size_of::<u16>();

    pub fn for_table(table: DocumentIdNamespace) -> Self {
        let mut prefix = table.metadata_key(Self::FAMILY);
        prefix.push(':');
        Self(prefix)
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

    pub(crate) fn location(&self, key: &str) -> StorageBackendResult<TupleLocation> {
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

    pub fn record(
        &self,
        catalog: &dyn crate::CatalogFacade,
        location: TupleLocation,
        xid: NonZeroU32,
    ) -> StorageBackendResult<()> {
        catalog.set_metadata(&self.key(location), &xid.to_string())
    }

    pub fn read(
        &self,
        catalog: &dyn crate::CatalogFacade,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<NonZeroU32>> {
        control.check()?;
        let limits = crate::catalog::input::CatalogInputLimits {
            maximum_key_bytes: control.memory().limit(),
            maximum_value_bytes: control.memory().limit(),
        };
        catalog
            .get_metadata_with_control(&self.key(location), limits, control)?
            .map(|text| {
                text.parse::<NonZeroU32>()
                    .map_err(|error| StorageBackendError::backend("decode heap retirement", error))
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
        let insertion = match self.0.get(&location) {
            Some(previous) if *previous == xid => None,
            Some(_) => {
                return Err(StorageBackendError::Other(
                    "heap slot already has a different retiring transaction".into(),
                ))
            }
            None => Some(self.0.prepare_insert(location, 0)?),
        };
        Ok(move || {
            if let Some(insertion) = insertion {
                insertion.publish(xid);
            }
        })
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
                self.prepare(location, xid)?();
                Ok(self)
            },
        )?)
    }
}
