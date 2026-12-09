//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence cache entries and nontransactional session observations.
use uqa_core::RelationIdentity;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSequenceValue {
    pub object_id: [u8; 16],
    pub value: i64,
}

impl uqa_core::memory::ObserveAllocations for SessionSequenceValue {
    fn may_own_allocations() -> bool {
        false
    }

    fn observe_allocations<'a>(
        &'a self,
        _: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionSequenceCache {
    pub object_id: [u8; 16],
    pub definition_generation: [u8; 16],
    pub next_value: i64,
    pub remaining: i64,
    pub autonomous: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SessionLastSequenceReference {
    pub relation: RelationIdentity,
    pub object_id: [u8; 16],
}

impl uqa_core::memory::ObserveAllocations for SessionLastSequenceReference {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.relation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NontransactionalSequenceValue {
    pub object_id: [u8; 16],
    pub current: i64,
    pub called: bool,
    pub log_count: i64,
    pub autonomous: bool,
}

mod history;
pub mod recovery;
pub use history::{NontransactionalSequenceValues, PreparedSequenceHistory, SequenceValueKey};
