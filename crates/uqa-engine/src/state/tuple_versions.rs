//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A bound table keeps its physical mark owner when a query pins a different generation of its rows.

use std::sync::Arc;
use uqa_storage::{
    memory_capture::{MemoryCaptureCell, MemoryCaptureKey, MemoryCaptureRegistry},
    mvcc::{CapturedTupleVersions, MemoryTupleVersions, TupleVersionMarks},
    read_control::StorageReadControl,
    PersistentStorageBackend, StorageBackendError, StorageBackendResult,
};

#[derive(Clone)]
pub(crate) enum TableTupleVersions {
    Memory(Arc<MemoryCaptureCell<MemoryTupleVersions>>),
    Persistent {
        backend: Arc<dyn PersistentStorageBackend>,
        cursor: Arc<parking_lot::Mutex<uqa_storage::document_store::TupleLocationCursor>>,
    },
}

impl TableTupleVersions {
    pub(crate) fn memory(data: MemoryTupleVersions) -> Self {
        Self::Memory(Arc::new(MemoryCaptureCell::new(data)))
    }

    pub(crate) fn persistent(backend: Arc<dyn PersistentStorageBackend>) -> Self {
        Self::Persistent {
            backend,
            cursor: Arc::default(),
        }
    }

    pub(crate) fn allocate(
        &self,
        table: uqa_storage::document_store::identifiers::DocumentIdNamespace,
        serialized: Option<&dyn uqa_storage::CatalogFacade>,
    ) -> StorageBackendResult<uqa_storage::TupleLocation> {
        match self {
            Self::Memory(versions) => versions.write().allocate(table),
            Self::Persistent { backend, cursor } => {
                let allocator = uqa_storage::document_store::identifiers::DocumentIdAllocator::new(
                    backend.identifier_allocator(),
                    table.object,
                    table.generation,
                )?;
                allocator.allocate_tuple_location(&mut cursor.lock(), serialized)
            }
        }
    }

    /// A catalog rebind for the same session retains the remainder of its reserved physical block.
    pub(crate) fn resume_session(&self, previous: &Self) {
        if let (Self::Persistent { cursor, .. }, Self::Persistent { cursor: prior, .. }) =
            (self, previous)
        {
            if !Arc::ptr_eq(cursor, prior) {
                let saved = *prior.lock();
                *cursor.lock() = saved;
            }
        }
    }

    pub(crate) fn owner(&self) -> StorageBackendResult<&dyn TupleVersionMarks> {
        match self {
            Self::Memory(marks) => Ok(&**marks),
            Self::Persistent { backend, .. } => backend.tuple_version_marks().ok_or_else(|| {
                StorageBackendError::Other("storage backend has no physical tuple marks".into())
            }),
        }
    }

    pub(crate) fn register(
        &mut self,
        registry: &MemoryCaptureRegistry,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        let Self::Memory(marks) = self else {
            return Err(StorageBackendError::Other(
                "persistent tuple marks cannot enter a memory capture".into(),
            ));
        };
        let marks = Arc::get_mut(marks).ok_or_else(|| {
            StorageBackendError::Other("tuple mark owner shared before table publication".into())
        })?;
        match control {
            Some(control) => marks.register_with_control(registry, control),
            None => marks.register(registry),
        }
    }

    pub(crate) fn key(&self) -> StorageBackendResult<MemoryCaptureKey<CapturedTupleVersions>> {
        match self {
            Self::Memory(marks) => marks.key(),
            Self::Persistent { .. } => Err(StorageBackendError::Other(
                "persistent tuple marks have no memory capture key".into(),
            )),
        }
    }
}

impl super::StorageContext {
    pub(crate) fn multi_xacts(
        &self,
    ) -> StorageBackendResult<&dyn uqa_storage::mvcc::MultiXactStore> {
        if let Some(groups) = &self.memory_multi_xacts {
            return Ok(groups.as_ref());
        }
        self.backend
            .as_ref()
            .and_then(|backend| backend.multi_xacts())
            .ok_or_else(|| {
                StorageBackendError::Other("storage backend has no MultiXact directory".into())
            })
    }

    pub(crate) fn table_tuple_versions(
        &self,
        persistence: uqa_sql::ast::RelationPersistence,
    ) -> TableTupleVersions {
        match &self.backend {
            Some(backend) if persistence != uqa_sql::ast::RelationPersistence::Temporary => {
                TableTupleVersions::persistent(backend.clone())
            }
            _ => TableTupleVersions::memory(MemoryTupleVersions::default()),
        }
    }
}
