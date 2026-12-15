//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepared images use the ordered native catalog codec. Their independent
//! generation changes on PREPARE and either second-phase outcome.

use super::{MemoryJournal, Records, SIGNATURE};
use crate::{
    catalog::encoded::CapturedCatalog,
    image_io::{ImageOwner, ImageReader},
    memory_capture::MemoryImageOwner,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};
use std::{io::Read, sync::Arc};
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{Budgeted, MemoryBudget},
};

#[derive(Clone)]
pub struct CapturedJournal {
    records: Arc<Budgeted<CapturedCatalog<SIGNATURE>>>,
    identity: MemoryImageOwner,
}

impl MemoryJournal {
    pub fn capture(&self, control: &StorageReadControl) -> StorageBackendResult<CapturedJournal> {
        Ok(CapturedJournal {
            records: self.0.capture(control)?.into_shared()?,
            identity: MemoryImageOwner::from_arc(&self.0),
        })
    }
}

impl ImageOwner for CapturedJournal {
    fn image_reader<'a>(
        &'a self,
        control: &'a StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'a>> {
        self.records.image_reader(control)
    }
}

impl CapturedJournal {
    pub fn reader(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'static>> {
        Ok(ImageReader::from_owner(self.clone(), control)?
            .with_image_owner(Some(self.identity.clone())))
    }
}

pub struct JournalInput(ImageDecoder<Records, StorageBackendError>);
impl JournalInput {
    pub fn new(
        control: &StorageReadControl,
        mutations: &MemoryBudget,
    ) -> StorageBackendResult<Self> {
        Ok(Self(Records::image_input(control, mutations)?))
    }
    pub fn advance(
        &mut self,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
    ) -> StorageBackendResult<Option<MemoryJournal>> {
        Ok(self
            .0
            .advance(reader, window)?
            .map(|records| MemoryJournal(Arc::new(records))))
    }
}
