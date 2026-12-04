//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable large object page stores selected by the memory transaction and its backup snapshot.

use super::{LargeObjectError, PageChange, PageTarget};
use crate::{
    document_store::{MemoryDocumentStore, MemoryDocumentStoreBuilder},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError, StorageBackendResult, StoredDocument,
};
use std::sync::Arc;
use uqa_core::image_io::ImageDecoder;
use uqa_core::memory::{Budgeted, BudgetedVec, MemoryBudget, RetainedMap, RetainedMapSnapshot};
use uqa_core::DocId;

#[derive(Clone)]
pub struct MemoryLargeObjectPages {
    stores: RetainedMap<u32, Arc<MemoryDocumentStore>>,
}

pub type CapturedLargeObjectPages = RetainedMapSnapshot<u32, Arc<MemoryDocumentStore>>;

struct PageEdits<'a> {
    original: &'a MemoryDocumentStore,
    replacements: BudgetedVec<(DocId, Budgeted<StoredDocument>)>,
    last: Option<DocId>,
}

impl PageTarget for PageEdits<'_> {
    fn source(&self) -> &dyn DocumentStore {
        self.original
    }

    fn put(
        &mut self,
        number: u32,
        bytes: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let id = super::rows::page_id(number);
        let metadata = self.original.get_metadata(id)?.unwrap_or_default();
        let (fields, memory) = super::rows::page_document(bytes, control)?.into_parts();
        self.replacements.push((
            id,
            Budgeted::new(StoredDocument::with_metadata(fields, metadata), memory),
        ))?;
        Ok(())
    }

    fn remove_after(
        &mut self,
        number: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        control.check()?;
        self.last = Some(super::rows::page_id(number));
        Ok(())
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        self.last = None;
        Ok(())
    }
}

/// Adopt the same stored tuple the native document image writer emitted. Validate the page before transferring its original memory reservation to the object.
pub fn page_image_input(
    pages: MemoryDocumentStoreBuilder,
    number: u32,
    maximum_bytes: usize,
    control: &StorageReadControl,
) -> StorageBackendResult<ImageDecoder<MemoryDocumentStoreBuilder, StorageBackendError>> {
    let original = control.clone();
    Ok(ImageDecoder::new(
        control.memory(),
        control.cancellation(),
        |mut reader| async move {
            let mut input = reader.input();
            let document =
                crate::document_store::image::read_document_image_from(&mut input).await?;
            input.end().await?;
            let data = super::rows::page_data(number, document.fields())?;
            original.check_value_size(data.len(), maximum_bytes)?;
            pages
                .add_document_from(super::rows::page_id(number), document, &mut input)
                .await
        },
    )?)
}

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

    pub fn into_mutation_budget(self, memory: &MemoryBudget) -> Self {
        Self {
            stores: self.stores.into_mutation_budget(memory),
        }
    }

    pub fn get(&self, oid: u32) -> Option<&Arc<MemoryDocumentStore>> {
        self.stores.get(&oid)
    }

    /// Stage changed pages under the operation allowance. Native index nodes and adopted page payloads retain the storage owner's allowance through publication and every shared snapshot.
    pub fn edit(
        &mut self,
        oid: u32,
        change: PageChange<'_>,
        control: &StorageReadControl,
    ) -> Result<(), LargeObjectError> {
        control.check()?;
        let owner = self.stores.budget();
        let staging = if owner.shares_allowance(control.memory()) {
            control.clone()
        } else {
            StorageReadControl::new(
                &control.memory().child(owner.available()),
                control.cancellation(),
            )
        };
        let empty;
        let original = if let Some(original) = self.get(oid) {
            original.as_ref()
        } else {
            empty = MemoryDocumentStore::new();
            &empty
        };
        let mut edits = PageEdits {
            original,
            replacements: BudgetedVec::new(staging.memory()),
            last: Some(DocId::MAX),
        };
        change.apply_to(&mut edits, &staging)?;
        let Some(last) = edits.last else {
            return Ok(self.remove(oid)?);
        };
        if edits.replacements.is_empty() {
            return Ok(());
        }
        let storage = StorageReadControl::new(owner, control.cancellation());
        let mut builder = MemoryDocumentStoreBuilder::copy_through(original, last, &storage)?;
        let (replacements, _slots) = edits.replacements.into_parts();
        for (id, row) in replacements {
            builder.put_document(id, row)?;
        }
        self.install(oid, builder.finish()?)?;
        Ok(())
    }

    pub fn install(&mut self, oid: u32, store: MemoryDocumentStore) -> StorageBackendResult<()> {
        if store.is_empty()? {
            self.remove(oid)?;
        } else {
            let bytes = store.retained_bytes()?;
            self.stores
                .prepare_insert(oid, bytes)?
                .publish(Arc::new(store));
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
