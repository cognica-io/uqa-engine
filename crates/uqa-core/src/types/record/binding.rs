//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invocation-local identity of a decoded tuple held by an expanded procedural record.

use std::sync::Arc;

use super::RecordValue;
use crate::memory::{AllocationObserver, ObserveAllocations};

/// An expanded record binding shares its input tuple with the original binding until a field is assigned. This identity is local to the invocation and is excluded from SQL equality and serialization.
#[derive(Debug, Clone)]
pub struct ExpandedRecordBinding(Arc<Binding>);

#[derive(Debug)]
struct Binding {
    /// Copies point directly to the binding that received the tuple.
    source: Option<Arc<Binding>>,
}

impl ExpandedRecordBinding {
    fn source(&self) -> &Arc<Binding> {
        self.0.source.as_ref().unwrap_or(&self.0)
    }

    #[must_use]
    pub fn shares_tuple_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.source(), other.source())
    }

    #[must_use]
    pub fn is_same_record(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(in crate::types) fn retained_bytes(&self) -> usize {
        let allocation = size_of::<Binding>() + 2 * size_of::<usize>();
        allocation * (1 + usize::from(self.0.source.is_some()))
    }
}

impl ObserveAllocations for ExpandedRecordBinding {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), crate::ValueRetentionError> {
        for owner in std::iter::once(&self.0).chain(self.0.source.iter()) {
            if observer.shared_owner(owner.as_ref())? {
                observer.allocation(size_of::<Binding>(), size_of::<Binding>())?;
            }
        }
        Ok(())
    }
}

impl RecordValue {
    /// Attach a fresh expanded variable to this decoded input tuple.
    #[must_use]
    pub fn into_expanded_record(mut self) -> Self {
        self.binding = Some(ExpandedRecordBinding(Arc::new(Binding { source: None })));
        self
    }

    /// A second variable references the same tuple through its own expanded record.
    #[must_use]
    pub fn into_assigned_record(mut self) -> Self {
        if let Some(binding) = &self.binding {
            self.binding = Some(ExpandedRecordBinding(Arc::new(Binding {
                source: Some(binding.source().clone()),
            })));
        }
        self
    }

    #[must_use]
    pub fn expanded_binding(&self) -> Option<&ExpandedRecordBinding> {
        self.binding.as_ref()
    }

    pub(in crate::types) fn copy_binding(&mut self, binding: Option<&ExpandedRecordBinding>) {
        self.binding = binding.cloned();
    }

    pub(super) fn binding_retained_bytes(&self) -> usize {
        self.binding
            .as_ref()
            .map_or(0, ExpandedRecordBinding::retained_bytes)
    }
}
