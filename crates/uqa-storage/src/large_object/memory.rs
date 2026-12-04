//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable large object page stores selected by the memory transaction and its backup snapshot.

use super::LargeObjectError;
use crate::{
    document_store::MemoryDocumentStore, read_control::StorageReadControl, DocumentStore,
    StorageBackendResult,
};
use std::sync::Arc;
use uqa_core::memory::{Budgeted, MemoryBudget, RetainedMap, RetainedMapSnapshot};

#[derive(Clone)]
pub struct MemoryLargeObjectPages {
    stores: RetainedMap<u32, Arc<MemoryDocumentStore>>,
}

pub type CapturedLargeObjectPages = RetainedMapSnapshot<u32, Arc<MemoryDocumentStore>>;

impl Default for MemoryLargeObjectPages {
    fn default() -> Self {
        Self::new(&MemoryBudget::new(usize::MAX))
    }
}

impl MemoryLargeObjectPages {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            stores: RetainedMap::new(memory),
        }
    }

    pub fn get(&self, oid: u32) -> Option<&Arc<MemoryDocumentStore>> {
        self.stores.get(&oid)
    }

    /// Only a successful operation replaces the selected object's generation.
    pub fn edit<R>(
        &mut self,
        oid: u32,
        update: impl FnOnce(&mut dyn DocumentStore) -> Result<R, LargeObjectError>,
    ) -> Result<R, LargeObjectError> {
        let mut store = self
            .get(oid)
            .map_or_else(MemoryDocumentStore::new, |current| {
                current.shared_snapshot()
            });
        let result = update(&mut store)?;
        self.install(oid, store)?;
        Ok(result)
    }

    pub fn install(&mut self, oid: u32, store: MemoryDocumentStore) -> StorageBackendResult<()> {
        if store.is_empty()? {
            self.remove(oid)?;
        } else {
            let bytes = store.retained_bytes()?;
            self.stores.insert(oid, Arc::new(store), bytes)?;
        }
        Ok(())
    }

    pub fn remove(&mut self, oid: u32) -> StorageBackendResult<()> {
        self.stores.remove(&oid)?;
        Ok(())
    }

    pub fn capture(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<CapturedLargeObjectPages>> {
        control.check()?;
        let view = self.stores.capture(control.memory())?;
        control.check()?;
        Ok(view)
    }
}
