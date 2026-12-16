//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A failed write permanently invalidates the invocation's output. A host
//! cannot publish a prefix by catching or ignoring a buffer error.

use super::{TypeError, TypeResult};
use uqa_core::memory::{BudgetedString, BudgetedVec, MemoryBudget, MemoryError};

#[derive(Debug, Clone, thiserror::Error)]
pub enum OutputError {
    #[error("extension input or output exceeds {0} bytes")]
    Size(usize),
    #[error("extension text contains a zero byte")]
    ZeroByte,
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

struct Output<T> {
    buffer: T,
    maximum: usize,
    failure: Option<OutputError>,
}

impl<T> Output<T> {
    fn new(buffer: T, maximum: usize) -> Self {
        Self {
            buffer,
            maximum,
            failure: None,
        }
    }
    fn append(
        &mut self,
        length: usize,
        additional: usize,
        write: impl FnOnce(&mut T) -> Result<(), OutputError>,
    ) -> TypeResult<()> {
        if let Some(error) = &self.failure {
            return Err(error.clone().into());
        }
        let result = if additional > self.maximum.saturating_sub(length) {
            Err(OutputError::Size(self.maximum))
        } else {
            write(&mut self.buffer)
        };
        result.map_err(|error| {
            self.failure = Some(error.clone());
            TypeError::from(error)
        })
    }
    fn finish(self) -> TypeResult<T> {
        match self.failure {
            Some(error) => Err(error.into()),
            None => Ok(self.buffer),
        }
    }
}

pub struct ByteOutput(Output<BudgetedVec<u8>>);
impl ByteOutput {
    pub(super) fn new(memory: &MemoryBudget, maximum: usize) -> Self {
        Self(Output::new(BudgetedVec::new(memory), maximum))
    }
    pub fn write(&mut self, bytes: &[u8]) -> TypeResult<()> {
        self.0.append(self.0.buffer.len(), bytes.len(), |output| {
            Ok(output.extend_from_slice(bytes)?)
        })
    }
    pub(super) fn finish(self) -> TypeResult<BudgetedVec<u8>> {
        self.0.finish()
    }
}

pub struct TextOutput(Output<BudgetedString>);
impl TextOutput {
    pub(super) fn new(memory: &MemoryBudget, maximum: usize) -> Self {
        Self(Output::new(BudgetedString::new(memory), maximum))
    }
    pub fn write(&mut self, text: &str) -> TypeResult<()> {
        self.0.append(self.0.buffer.len(), text.len(), |output| {
            if text.contains('\0') {
                return Err(OutputError::ZeroByte);
            }
            Ok(output.push_str(text)?)
        })
    }
    pub(super) fn finish(self) -> TypeResult<BudgetedString> {
        self.0.finish()
    }
}
