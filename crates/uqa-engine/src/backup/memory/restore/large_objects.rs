//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore ordered large object pages into the private memory generation.

use crate::state::{CatalogCell, CatalogGeneration, DurableCatalogState};
use std::io::Read;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::MemoryBudget,
};
use uqa_sql::catalog::security::large_objects::LargeObjects;
use uqa_storage::{
    document_store::MemoryDocumentStoreBuilder,
    large_object::{page_image_input, MemoryLargeObjectPages},
    memory_capture::MemoryCaptureRegistry,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

pub(super) struct PageInput {
    stores: MemoryLargeObjectPages,
    oid: Option<u32>,
    pages: Option<MemoryDocumentStoreBuilder>,
    input: Option<ImageDecoder<MemoryDocumentStoreBuilder, StorageBackendError>>,
}

impl PageInput {
    pub(super) fn new(memory: &MemoryBudget) -> Self {
        Self {
            stores: MemoryLargeObjectPages::new(memory),
            oid: None,
            pages: None,
            input: None,
        }
    }

    fn finish_object(&mut self) -> StorageBackendResult<()> {
        if let Some(oid) = self.oid.take() {
            let pages = self
                .pages
                .take()
                .ok_or_else(|| StorageBackendError::Other("incomplete large object page".into()))?;
            self.stores.install(oid, pages.finish()?)?;
        }
        Ok(())
    }

    pub(super) fn read(
        &mut self,
        address: (u32, u32),
        reader: &mut dyn Read,
        objects: &LargeObjects,
        window: ImageDecodeWindow,
        maximum_bytes: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let (oid, page) = address;
        if self.oid != Some(oid) {
            self.finish_object()?;
            if !objects.contains_key(&oid) {
                return Err(StorageBackendError::Other(format!(
                    "large object page refers to missing object {oid}"
                )));
            }
            self.oid = Some(oid);
            self.pages = Some(MemoryDocumentStoreBuilder::new(control));
        }
        let input = match self.input.as_mut() {
            Some(input) => input,
            None => self.input.insert(page_image_input(
                self.pages.take().expect("selected large object"),
                page,
                maximum_bytes,
                control,
            )?),
        };
        let Some(pages) = input.advance(reader, window)? else {
            return Ok(false);
        };
        self.pages = Some(pages);
        self.input = None;
        Ok(true)
    }

    pub(super) fn finish(
        mut self,
        durable: &mut DurableCatalogState,
        registry: &MemoryCaptureRegistry,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        self.finish_object()?;
        durable.large_object_pages = CatalogCell::capture_resource_with_control(
            CatalogGeneration::with_budget(
                self.stores.into_mutation_budget(mutations),
                control.memory(),
            )?,
            registry,
            MemoryLargeObjectPages::capture,
            Some(control),
        )?;
        Ok(())
    }
}
