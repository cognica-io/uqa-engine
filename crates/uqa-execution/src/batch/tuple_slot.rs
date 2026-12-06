//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical tuple representation retained when a query supplies a row to a write.

use std::sync::Arc;
use uqa_storage::DocumentMetadata;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum TupleSlot {
    #[default]
    Virtual,
    Heap(Arc<HeapSlot>),
    Minimal(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HeapSlot {
    pub(crate) metadata: DocumentMetadata,
    width: usize,
}

impl TupleSlot {
    pub(crate) fn heap(metadata: DocumentMetadata, width: usize) -> Self {
        Self::Heap(Arc::new(HeapSlot { metadata, width }))
    }

    fn width(&self) -> Option<usize> {
        match self {
            Self::Virtual => None,
            Self::Heap(slot) => Some(slot.width),
            Self::Minimal(width) => Some(*width),
        }
    }

    pub(super) fn prefix(&self, width: usize) -> Self {
        if self.width() == Some(width) {
            self.clone()
        } else {
            Self::Virtual
        }
    }

    pub(crate) fn projection(&self, slots: impl ExactSizeIterator<Item = usize>) -> Self {
        let width = slots.len();
        if self.width() == Some(width) && slots.eq(0..width) {
            self.clone()
        } else {
            Self::Virtual
        }
    }
}
