//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each populated large object page is an independently addressable record at the selected memory cut.

use super::entries::unit;
use crate::state::SnapshotCut;
use std::{ops::Bound, sync::Arc};
use uqa_core::{memory::Budgeted, DocId};
use uqa_storage::{
    backup::{BackupResult, MemoryImageFamily, MemoryImageKey, NativeImageStep, UnitKind},
    document_store::read_document_ids,
    image_io::{ImageOwner, ImageReader},
    large_object::{page_number, CapturedLargeObjectPages},
    memory_capture::CapturedMemoryValue,
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError, StorageBackendResult,
};

#[derive(Default)]
pub(super) struct PageCursor {
    previous: Option<(u32, DocId)>,
}

struct Page {
    root: Arc<Budgeted<CapturedMemoryValue<CapturedLargeObjectPages>>>,
    oid: u32,
    document: DocId,
}

impl ImageOwner for Page {
    fn image_reader<'a>(
        &'a self,
        control: &'a StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'a>> {
        let store = self.root.get()?.get(&self.oid).expect("selected object");
        store
            .image_document_reader(self.document, control)?
            .ok_or_else(|| {
                StorageBackendError::Other("captured large object page is missing".into())
            })?
            .with_source_control(Some(self.root.read_control()), control)
    }
}

impl PageCursor {
    pub(super) fn next(
        &mut self,
        source: &SnapshotCut,
        control: &StorageReadControl,
    ) -> BackupResult<NativeImageStep> {
        let root = source.resources.large_object_pages.captured(&source.cut)?;
        let objects = root.get()?;
        let mut bound = Bound::Unbounded;
        if let Some((oid, previous)) = &self.previous {
            let store = objects.get(oid).expect("captured object remains selected");
            let ids = read_document_ids(store.as_ref(), Some(*previous), 1, control)?;
            if let Some(&document) = ids.first() {
                return self.emit(
                    Page {
                        root,
                        oid: *oid,
                        document,
                    },
                    control,
                );
            }
            bound = Bound::Excluded(oid);
        }
        let Some((&oid, store)) = objects.first_from(bound) else {
            return Ok(NativeImageStep::Complete);
        };
        let ids = read_document_ids(store.as_ref(), None, 1, control)?;
        let document = *ids.first().ok_or_else(|| {
            StorageBackendError::Other("empty store in captured large object page directory".into())
        })?;
        self.emit(
            Page {
                root,
                oid,
                document,
            },
            control,
        )
    }

    fn emit(&mut self, page: Page, control: &StorageReadControl) -> BackupResult<NativeImageStep> {
        let key = MemoryImageKey::large_object(page.oid, page_number(page.document)?, control)?;
        self.previous = Some((page.oid, page.document));
        Ok(unit(
            MemoryImageFamily::LargeObjectPage,
            key,
            UnitKind::Record,
            ImageReader::from_owner(page, control)?,
        ))
    }
}
