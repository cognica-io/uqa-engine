//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query-owned provider reads share allocation limits and cancellation with their consumers.

use crate::StorageBackendResult;
use uqa_core::memory::{MemoryBudget, MemoryError};
pub use uqa_core::CancellationToken;

pub type ValueReadVisitor<'a> = dyn FnMut(Option<&[u8]>) -> StorageBackendResult<()> + 'a;
pub type KeyValueReadVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> StorageBackendResult<()> + 'a;
/// Return false to stop before the next record is read.
pub type KeyValueWhileVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> StorageBackendResult<bool> + 'a;
pub type KeyReadVisitor<'a> = dyn FnMut(&[u8]) -> StorageBackendResult<()> + 'a;

#[derive(Clone, Debug)]
pub struct StorageReadControl {
    memory: MemoryBudget,
    cancellation: CancellationToken,
    temporary_files: Option<crate::temporary_file::FileBudget>,
}
impl StorageReadControl {
    pub fn with_limit(limit: usize) -> Self {
        Self {
            memory: MemoryBudget::new(limit),
            cancellation: CancellationToken::new(),
            temporary_files: None,
        }
    }
    pub fn new(memory: &MemoryBudget, cancellation: &CancellationToken) -> Self {
        Self {
            memory: memory.clone(),
            cancellation: cancellation.clone(),
            temporary_files: None,
        }
    }
    pub fn memory(&self) -> &MemoryBudget {
        &self.memory
    }
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    /// Admit temporary values to this read's memory and cancellation scope.
    pub fn production_control(&self) -> uqa_core::memory::ProductionControl<'_> {
        uqa_core::memory::ProductionControl::new(
            &self.memory,
            &self.cancellation,
            &self.cancellation,
        )
    }

    /// Resolve an already durable operation after a lost reply or cancellation. Completion keeps the original memory and temporary-file allowances.
    pub fn for_durable_completion(&self) -> Self {
        Self {
            cancellation: CancellationToken::new(),
            ..self.clone()
        }
    }

    /// Limit a maintenance consumer while retaining the owning session's allocation and cancellation controls.
    pub fn with_memory_limit(&self, maximum_bytes: usize) -> Self {
        Self {
            memory: self.memory.child(maximum_bytes),
            ..self.clone()
        }
    }

    /// Attach a new physical ciphertext allowance to temporary files created by controlled image validation. Clones share this allowance, memory and cancellation; already retained source files keep their existing owner. Without this option, the existing standalone validation has no temporary-file quota.
    pub fn with_temporary_limit(&self, maximum_bytes: u64) -> Self {
        self.with_file_budget(&crate::temporary_file::FileBudget::new(maximum_bytes))
    }

    pub(crate) fn with_file_budget(&self, files: &crate::temporary_file::FileBudget) -> Self {
        Self {
            temporary_files: Some(files.clone()),
            ..self.clone()
        }
    }

    pub(crate) fn file_budget(&self) -> Option<&crate::temporary_file::FileBudget> {
        self.temporary_files.as_ref()
    }
    pub(crate) fn shares_context(&self, other: &Self) -> bool {
        self.memory.shares_allowance(&other.memory)
            && self.cancellation.shares_signal(&other.cancellation)
            && match (&self.temporary_files, &other.temporary_files) {
                (None, None) => true,
                (Some(left), Some(right)) => left.shares_allowance(right),
                _ => false,
            }
    }
    pub fn check(&self) -> StorageBackendResult<()> {
        self.cancellation.check()?;
        Ok(())
    }

    /// Validate an encoded value's size before materializing it. Provider workspace and returned bytes still share this control's memory allowance.
    pub fn check_value_size(&self, bytes: usize, maximum: usize) -> StorageBackendResult<()> {
        self.check()?;
        if bytes > maximum {
            return Err(MemoryError::Limit {
                required: bytes,
                limit: maximum,
            }
            .into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_completion_keeps_both_allowances_after_the_request_is_cancelled() {
        let original = StorageReadControl::with_limit(16).with_temporary_limit(127);
        let allocation = original.memory().reserve(11).unwrap();
        let completion = original.for_durable_completion();
        original.cancellation().cancel();
        assert!(original.check().is_err());
        completion.check().unwrap();
        assert_eq!(completion.memory().available(), 5);
        assert!(original
            .file_budget()
            .unwrap()
            .shares_allowance(completion.file_budget().unwrap()));
        drop(allocation);
        assert_eq!(completion.memory().available(), 16);
    }
}
