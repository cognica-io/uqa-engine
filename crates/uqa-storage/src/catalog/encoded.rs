//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Opaque catalogs retain immutable catalog roots without copying unrelated payloads.

use uqa_core::memory::{Budgeted, MemoryBudget, MemoryError, RetainedMap, RetainedMapSnapshot};

use crate::{read_control::StorageReadControl, StorageBackendResult};

use super::ordering::compare_bytes;
use crate::StorageBackendError;
use std::cmp::Ordering;
use uqa_core::{image_io::AsyncImageInput, memory::MapKeyInput};

mod image;
/// Stored items own their payload. The image boundary validates a pair
/// before publishing it into the same retained tree used for live writes.
pub trait CatalogItem:
    Clone + Ord + std::borrow::Borrow<Self::Lookup> + AsRef<[u8]> + Send + Sync + 'static
{
    type Lookup: Ord + ?Sized;
    fn capacity(&self) -> usize;
    fn read(
        input: &mut AsyncImageInput<'_>,
    ) -> impl std::future::Future<Output = StorageBackendResult<Budgeted<Self>>> + Send;
    fn validate(_key: &Self, _payload: &Self) -> StorageBackendResult<()> {
        Ok(())
    }
}
impl CatalogItem for String {
    type Lookup = str;
    fn capacity(&self) -> usize {
        String::capacity(self)
    }
    async fn read(input: &mut AsyncImageInput<'_>) -> StorageBackendResult<Budgeted<Self>> {
        Ok(input.text().await?)
    }
}

/// Ordered, transactionally replaceable binary or text metadata. Clones share an immutable root; updates copy only the affected tree path and never clone another entry's encoded payload.
#[derive(Clone)]
pub struct EncodedCatalog<const SIGNATURE: u64, T: CatalogItem = String> {
    values: RetainedMap<T, Budgeted<T>>,
}

impl<const SIGNATURE: u64, T: CatalogItem> Default for EncodedCatalog<SIGNATURE, T> {
    fn default() -> Self {
        Self::new(&MemoryBudget::new(usize::MAX))
    }
}

impl<const SIGNATURE: u64, T: CatalogItem> EncodedCatalog<SIGNATURE, T> {
    /// Allowance for future native edits; existing entries retain their original payload owners.
    pub fn budget(&self) -> &MemoryBudget {
        self.values.budget()
    }

    /// Keep existing image payloads and reservations in place while selecting the allowance for future native replacements.
    pub fn into_mutation_budget(self, memory: &MemoryBudget) -> Self {
        Self {
            values: self.values.into_mutation_budget(memory),
        }
    }

    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            values: RetainedMap::new(memory),
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn get(&self, name: &T::Lookup) -> Option<&T> {
        self.values.get(name).map(|value| &**value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&T, &T)> {
        self.values.iter().map(|(name, value)| (name, &**value))
    }

    /// Failed path admission leaves both membership and its retained-payload total unchanged.
    pub fn insert(&mut self, name: T, encoded: T) -> Result<(), MemoryError> {
        let payload_bytes = name
            .capacity()
            .checked_add(encoded.capacity())
            .ok_or(MemoryError::SizeOverflow)?;
        let memory = self.values.budget().reserve(payload_bytes)?;
        self.insert_admitted(name, Budgeted::new(encoded, memory))
    }

    pub(crate) fn insert_admitted(
        &mut self,
        name: T,
        encoded: Budgeted<T>,
    ) -> Result<(), MemoryError> {
        let size = encoded.reserved_bytes();
        self.values.insert(name, encoded, size)
    }

    pub(crate) fn range_from(
        &self,
        start: std::ops::Bound<&T::Lookup>,
    ) -> impl Iterator<Item = (&T, &T)> {
        self.values
            .range_from(start)
            .map(|(name, value)| (name, &**value))
    }
    pub fn remove(&mut self, name: &T::Lookup) -> Result<bool, MemoryError> {
        self.values.remove(name)
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Build a replacement before publication, preserving the original root on failure.
    pub fn replace(&mut self, values: impl IntoIterator<Item = (T, T)>) -> Result<(), MemoryError> {
        let mut candidate = Self::new(self.values.budget());
        for (name, encoded) in values {
            candidate.insert(name, encoded)?;
        }
        *self = candidate;
        Ok(())
    }

    /// Admit the entire retained root independently, in constant work and without enumerating keys or copying payloads. Later reads borrow the selected entries in order.
    pub fn capture(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<CapturedCatalog<SIGNATURE, T>>> {
        control.check()?;
        let (values, memory) = self.values.capture(control.memory())?.into_parts();
        control.check()?;
        Ok(Budgeted::new(CapturedCatalog { values }, memory))
    }
}

/// One immutable catalog generation. Its containing reservation owns the complete structural and encoded-payload retention, independently of other captures and later writes.
pub struct CapturedCatalog<const SIGNATURE: u64, T: CatalogItem = String> {
    values: RetainedMapSnapshot<T, Budgeted<T>>,
}

impl<const SIGNATURE: u64, T: CatalogItem> CapturedCatalog<SIGNATURE, T> {
    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn get(&self, name: &T::Lookup) -> Option<&T> {
        self.values.get(name).map(|value| &**value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&T, &T)> {
        self.values.iter().map(|(name, value)| (name, &**value))
    }
}

impl<const SIGNATURE: u64, T: CatalogItem> EncodedCatalog<SIGNATURE, T> {
    /// Both persistent and native image input transfer the original name/value reservation. Complete retained comparisons and path admission precede infallible publication; failures consume only this private candidate.
    pub(super) async fn insert_restored_from(
        mut self,
        name: T,
        encoded: Budgeted<T>,
        input: &mut AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        input.checkpoint().await?;
        let bytes = encoded.reserved_bytes();
        self.values
            .prepare_insert_from(name, bytes, &mut Names(input))
            .await?
            .publish(encoded);
        input.checkpoint().await?;
        Ok(self)
    }
}

struct Names<'a, 'c>(&'a mut AsyncImageInput<'c>);
impl<T: CatalogItem> MapKeyInput<T> for Names<'_, '_> {
    type Error = StorageBackendError;

    async fn checkpoint(&mut self) -> StorageBackendResult<()> {
        self.0.checkpoint().await.map_err(Into::into)
    }

    async fn compare(&mut self, left: &T, right: &T) -> StorageBackendResult<Ordering> {
        compare_bytes(left.as_ref(), right.as_ref(), self.0).await
    }
}
