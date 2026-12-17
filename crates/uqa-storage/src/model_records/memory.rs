//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Memory transactions retain immutable roots. Each accepted batch replaces
//! just the affected paths. Rollback and captured readers keep the old root.

use super::{ModelNamespace, ModelRead, ModelRecordKey, ModelView, ModelWrite};
use crate::{
    catalog::encoded::{CapturedCatalog, CatalogItem, EncodedCatalog},
    key_value::{KeyValueRead, KeyValueReadRevision},
    mvcc::VersionError,
    read_control::{
        KeyValueReadVisitor, KeyValueWhileVisitor, StorageReadControl, ValueReadVisitor,
    },
    KeyValueBatch, StorageBackendResult,
};
use std::{borrow::Borrow, ops::Bound};
use uqa_core::{
    image_io::AsyncImageInput,
    memory::{Budgeted, BudgetedVec, MemoryBudget, MemoryError},
};

const SIGNATURE: u64 = u64::from_le_bytes(*b"UQAMDL01");
pub type MemoryModelRecords = EncodedCatalog<SIGNATURE, ModelBytes>;
pub type CapturedModelRecords = CapturedCatalog<SIGNATURE, ModelBytes>;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelBytes(Vec<u8>);

impl Borrow<[u8]> for ModelBytes {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}
impl AsRef<[u8]> for ModelBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl CatalogItem for ModelBytes {
    type Lookup = [u8];
    fn capacity(&self) -> usize {
        self.0.capacity()
    }
    async fn read(input: &mut AsyncImageInput<'_>) -> StorageBackendResult<Budgeted<Self>> {
        let (bytes, lease) = input.bytes().await?.into_parts();
        Ok(Budgeted::new(Self(bytes), lease))
    }
    fn validate(key: &Self, payload: &Self) -> StorageBackendResult<()> {
        ModelRecordKey::validate(&key.0, &payload.0).map_err(VersionError::into_storage_error)
    }
}

struct Read<'a> {
    source: &'a MemoryModelRecords,
    control: &'a StorageReadControl,
    revision: KeyValueReadRevision,
}
impl<'a> Read<'a> {
    fn new(source: &'a MemoryModelRecords, control: &'a StorageReadControl) -> Self {
        Self {
            source,
            control,
            revision: KeyValueReadRevision::fresh(),
        }
    }
    fn view(&self) -> ModelView<'_> {
        ModelView {
            layout: &ModelRecordKey,
            reader: self,
            control: self.control,
        }
    }
}

impl KeyValueRead for Read<'_> {
    fn control(&self) -> &StorageReadControl {
        self.control
    }
    fn revision(&self, _: &[&[u8]]) -> StorageBackendResult<KeyValueReadRevision> {
        self.control.check()?;
        Ok(self.revision.clone())
    }
    fn visit_value(
        &self,
        key: &[u8],
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.visit_value_budgeted(key, self.control, visit)
    }
    fn visit_value_budgeted(
        &self,
        key: &[u8],
        control: &StorageReadControl,
        visit: &mut ValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        visit(self.source.get(key).map(AsRef::as_ref))
    }
    fn visit_prefix(
        &self,
        prefix: &[u8],
        visit: &mut KeyValueReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.visit_prefix_while(prefix, None, usize::MAX, self.control, &mut |key, value| {
            visit(key, value)?;
            Ok(true)
        })
    }
    fn visit_prefix_while(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
        control: &StorageReadControl,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        let from = after
            .filter(|key| *key >= prefix)
            .map_or(Bound::Included(prefix), Bound::Excluded);
        for (key, value) in self.source.range_from(from).take(limit) {
            control.check()?;
            if !key.0.starts_with(prefix) || !visit(&key.0, &value.0)? {
                break;
            }
        }
        Ok(())
    }
}

struct Write<'a> {
    destination: &'a mut MemoryModelRecords,
    candidate: MemoryModelRecords,
    control: &'a StorageReadControl,
}

fn copy(bytes: &[u8], budget: &MemoryBudget) -> Result<Budgeted<ModelBytes>, MemoryError> {
    let mut data = BudgetedVec::new(budget);
    data.extend_from_slice(bytes)?;
    let (bytes, lease) = data.into_parts();
    Ok(Budgeted::new(ModelBytes(bytes), lease))
}

impl KeyValueBatch for Write<'_> {
    fn put(&mut self, key: &[u8], value: &[u8]) -> StorageBackendResult<()> {
        let budget = self.candidate.budget();
        let (key, mut lease) = copy(key, budget)?.into_parts();
        let (payload, other) = copy(value, budget)?.into_parts();
        lease.absorb(other);
        self.candidate
            .insert_admitted(key, Budgeted::new(payload, lease))?;
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> StorageBackendResult<()> {
        self.candidate.remove(key)?;
        Ok(())
    }
    fn delete_prefix(&mut self, prefix: &[u8]) -> StorageBackendResult<()> {
        for (key, _) in self.destination.range_from(Bound::Included(prefix)) {
            self.control.check()?;
            if !key.0.starts_with(prefix) {
                break;
            }
            self.candidate.remove(&key.0)?;
        }
        Ok(())
    }
    fn commit(self: Box<Self>) -> StorageBackendResult<()> {
        self.control.check()?;
        *self.destination = self.candidate;
        Ok(())
    }
}

impl MemoryModelRecords {
    pub fn visit(
        &self,
        read: ModelRead<'_>,
        control: &StorageReadControl,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> StorageBackendResult<()> {
        Read::new(self, control)
            .view()
            .visit(read, None, visit)
            .map_err(VersionError::into_storage_error)
    }
    pub fn apply(
        &mut self,
        namespace: ModelNamespace,
        write: ModelWrite<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let source = self.clone();
        let mut batch = Box::new(Write {
            candidate: source.clone(),
            destination: self,
            control,
        });
        Read::new(&source, control)
            .view()
            .apply(namespace, write, &mut *batch)
            .map_err(VersionError::into_storage_error)?;
        batch.commit()
    }
}

#[cfg(test)]
mod tests;
