//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed deferred constraint work registered by the mutation protocol.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferredCheckKind {
    Unique,
    ForeignKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredConstraintCheck {
    pub kind: DeferredCheckKind,
    /// The catalog identity selected when the row change scheduled the check.
    pub constraint: uqa_sql::catalog::constraints::ConstraintIdentity,
    pub firing_relation: uqa_core::RelationIdentity,
    pub row: Option<crate::row_locks::RowLockKey>,
    /// The original referenced key that fired this check. Child-row checks and
    /// relation-only constraint events have no retained parent key.
    pub referenced_values: Option<std::sync::Arc<[uqa_core::Value]>>,
}

impl uqa_core::memory::ObserveAllocations for DeferredConstraintCheck {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.constraint)?;
        observer.child(&self.firing_relation)?;
        observer.child(&self.referenced_values)
    }
}
