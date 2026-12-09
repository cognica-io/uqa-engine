//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A provider's physical database file and the byte range it actually transfers.

use crate::{PersistentStorageIdentity, StorageBackendResult};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
};
pub use uqa_core::io_usage::active::FileOperation;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod shared;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(test)]
mod tests;
use uqa_core::io_usage::{
    active::{transfer_result, ActiveIORegistry, FileTransfer, FileTransferFlags},
    IOContext,
};

/// All open files and SQL sessions for one canonical database path share its handle slots.
pub fn registry_for_canonical_path(path: &Path) -> Arc<ActiveIORegistry> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Weak<ActiveIORegistry>>>> = OnceLock::new();
    let mut files = FILES.get_or_init(Default::default).lock();
    if let Some(registry) = files.get(path).and_then(Weak::upgrade) {
        return registry;
    }
    files.retain(|_, registry| registry.strong_count() != 0);
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    let registry = Arc::new(ActiveIORegistry::with_shared_slots(Arc::new(
        shared::Table::new(path),
    )));
    #[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
    let registry = Arc::new(ActiveIORegistry::default());
    files.insert(path.to_owned(), Arc::downgrade(&registry));
    registry
}

#[derive(Clone)]
pub struct DatabaseFileIO {
    path: Arc<Path>,
    registry: Arc<ActiveIORegistry>,
}

impl fmt::Debug for DatabaseFileIO {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DatabaseFileIO")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl DatabaseFileIO {
    pub fn open(path: &Path) -> StorageBackendResult<Self> {
        let path = Self::canonical_file(path)?;
        let registry = registry_for_canonical_path(&path);
        Ok(Self { path, registry })
    }

    fn canonical_file(path: &Path) -> StorageBackendResult<Arc<Path>> {
        let PersistentStorageIdentity::File(path) =
            PersistentStorageIdentity::for_database_path(path)?
        else {
            unreachable!("a database file has a file identity")
        };
        Ok(Arc::from(path))
    }

    /// A database can write a replacement file before atomically installing it at its ordinary pathname.
    pub fn related_file(&self, path: &Path) -> StorageBackendResult<Self> {
        Ok(Self {
            path: Self::canonical_file(path)?,
            registry: Arc::clone(&self.registry),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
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
            &self.registry,
            FileTransfer {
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
                test_support::before(&self.registry, &self.path, operation, offset, length);
                perform()
            },
            raw_result,
        )
    }
}
