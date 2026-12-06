//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bound tables retain a physical header reader. Persistent writes use the invoking storage session.

use std::sync::Arc;
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    memory_capture::{MemoryCaptureCell, MemoryCaptureKey, MemoryCaptureRegistry},
    mvcc::{CapturedTupleVersions, MemoryTupleVersions, TupleVersionMark, TupleVersionMarks},
    read_control::StorageReadControl,
    PersistentStorageBackend, StorageBackendError, StorageBackendResult,
};

#[derive(Clone)]
pub(crate) enum TableTupleVersions {
    Memory(Arc<MemoryCaptureCell<MemoryTupleVersions>>),
    Persistent {
        reader: Arc<dyn PersistentStorageBackend>,
        cursor: Arc<parking_lot::Mutex<uqa_storage::document_store::TupleLocationCursor>>,
    },
}

impl TableTupleVersions {
    pub(crate) fn memory(data: MemoryTupleVersions) -> Self {
        Self::Memory(Arc::new(MemoryCaptureCell::new(data)))
    }

    pub(crate) fn persistent(reader: Arc<dyn PersistentStorageBackend>) -> Self {
        Self::Persistent {
            reader,
            cursor: Arc::default(),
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

    pub(crate) fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: uqa_storage::TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        let marks: &dyn TupleVersionMarks = match self {
            Self::Memory(marks) => &**marks,
            Self::Persistent { reader, .. } => persistent_marks(Some(reader.as_ref()))?,
        };
        marks.read_mark(table, location, control)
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

fn persistent_marks(
    backend: Option<&dyn PersistentStorageBackend>,
) -> StorageBackendResult<&dyn TupleVersionMarks> {
    backend
        .and_then(PersistentStorageBackend::tuple_version_marks)
        .ok_or_else(|| {
            StorageBackendError::Other("storage backend has no physical tuple marks".into())
        })
}

impl crate::Engine {
    pub(crate) fn allocate_tuple_location(
        &self,
        table: &crate::TableState,
    ) -> StorageBackendResult<uqa_storage::TupleLocation> {
        match &table.tuple_versions {
            TableTupleVersions::Memory(versions) => {
                versions.write().allocate(table.document_id_namespace())
            }
            TableTupleVersions::Persistent { cursor, .. } => self
                .table_identifier_allocator(table)?
                .allocate_tuple_location(&mut cursor.lock(), self.serialized_tuple_catalog(table)),
        }
    }
}

impl super::StorageContext {
    pub(crate) fn tuple_mark_writer<'a>(
        &'a self,
        table: &'a TableTupleVersions,
    ) -> StorageBackendResult<&'a dyn TupleVersionMarks> {
        match table {
            TableTupleVersions::Memory(marks) => Ok(&**marks),
            TableTupleVersions::Persistent { .. } => persistent_marks(self.backend.as_deref()),
        }
    }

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
