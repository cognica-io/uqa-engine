//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical tuple representation retained when a query supplies a row to a write.

use std::sync::Arc;
use uqa_core::{
    memory::{AllocationObserver, ObserveAllocations},
    ValueRetentionError,
};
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

impl ObserveAllocations for TupleSlot {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            Self::Virtual => Ok(()),
            Self::Physical(slot) => observer.child(slot),
        }
    }
}

impl ObserveAllocations for PhysicalSlot {
    fn observe_allocations<'a>(
        &'a self,
        _: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self { width, heap } = self;
        // The descriptor and its optional heap header live inline in the same allocation.
        let _ = (*width, *heap);
        Ok(())
    }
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
