//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A provider's physical database file and the byte range it actually transfers.

use std::{io, path::Path, sync::Arc};
pub use uqa_core::io_usage::active::FileOperation;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(test)]
mod tests;
use uqa_core::io_usage::{
    active::{transfer_result, FileTransfer, FileTransferFlags},
    IOContext,
};

#[derive(Debug)]
pub struct DatabaseFileIO {
    path: Arc<Path>,
}

impl DatabaseFileIO {
    pub fn new(path: &Path) -> Self {
        Self {
            path: Arc::from(path),
        }
    }

    pub fn transfer(
        &self,
        operation: FileOperation,
        offset: u64,
        length: usize,
        perform: impl FnOnce() -> io::Result<usize>,
    ) -> io::Result<usize> {
        self.observe(operation, offset, length, perform, transfer_result)
    }

    /// Preserve the provider's native return value. Some file APIs report a short transfer without exposing the number of bytes transferred.
    pub fn observe<R>(
        &self,
        operation: FileOperation,
        offset: u64,
        length: usize,
        perform: impl FnOnce() -> R,
        raw_result: impl FnOnce(&R) -> Option<i32>,
    ) -> R {
        IOContext::file_transfer(
            || FileTransfer {
                path: Arc::clone(&self.path),
                operation,
                offset,
                length,
                // This call borrows the provider's process-local buffer until the buffered file operation returns. Its completion carries no separate buffer identifiers.
                flags: FileTransferFlags {
                    synchronous: true,
                    local_memory: true,
                    buffered: true,
                },
                handle_data_len: 0,
            },
            || {
                #[cfg(feature = "test-support")]
                test_support::before(&self.path, operation, offset, length);
                perform()
            },
            raw_result,
        )
    }
}
