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
    Physical(Arc<PhysicalSlot>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PhysicalSlot {
    width: usize,
    /// A minimal tuple has a descriptor but no stored heap header.
    pub(crate) heap: Option<DocumentMetadata>,
}

impl TupleSlot {
    pub(crate) fn heap(metadata: DocumentMetadata, width: usize) -> Self {
        Self::Physical(Arc::new(PhysicalSlot {
            width,
            heap: Some(metadata),
        }))
    }

    /// A sort or CTE reader shares one minimal descriptor across its output rows.
    pub(crate) fn minimal(width: usize) -> Self {
        Self::Physical(Arc::new(PhysicalSlot { width, heap: None }))
    }

    fn width(&self) -> Option<usize> {
        match self {
            Self::Virtual => None,
            Self::Physical(slot) => Some(slot.width),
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
