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

    pub(crate) fn installations(&self) -> Option<&dyn uqa_storage::mvcc::TupleVersionDirectory> {
        match self {
            Self::Memory(marks) => marks.installations(),
            Self::Persistent { reader, .. } => reader.tuple_version_marks()?.installations(),
        }
    }

    pub(crate) fn retirement_history(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::mvcc::DatabaseId>> {
        self.installations()
            .map_or(Ok(None), |directory| directory.history(control))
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

impl crate::Engine {
    pub(crate) fn resume_tuple_block(&self, table: &crate::TableState) {
        if let TableTupleVersions::Persistent { cursor, .. } = &table.tuple_versions {
            let namespace = table.document_id_namespace();
            if let Some(reservation) = self.session.displaced_tuple_blocks.lock().get(&namespace) {
                *cursor.lock() = *reservation;
            }
        }
    }

    /// Count retirements visible to the same storage snapshot that ANALYZE samples.
    pub(crate) fn heap_retirement_count(
        &self,
        table: &crate::TableState,
        control: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        match &table.tuple_versions {
            TableTupleVersions::Memory(_) => {
                let capture = table.heap_retirements.read().capture(control)?;
                u64::try_from(capture.len())
                    .map_err(|error| StorageBackendError::backend("count heap retirements", error))
            }
            TableTupleVersions::Persistent { .. } => {
                let catalog = self.storage.catalog.as_deref().ok_or_else(|| {
                    StorageBackendError::Other("persistent table has no catalog session".into())
                })?;
                let keys =
                    uqa_storage::mvcc::HeapRetirementKeys::for_table(table.document_id_namespace());
                let mut locations = catalog.heap_retirement_locations(&keys, control)?;
                locations.try_fold(0_u64, |count, row| {
                    control.check()?;
                    row.map(|_| count + 1)
                })
            }
        }
    }

    pub(crate) fn reclaim_heap_retirements(
        &self,
        table: &crate::TableState,
        control: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        if table.tuple_versions.installations().is_none() {
            return self.heap_retirement_count(table, control);
        }
        let namespace = table.document_id_namespace();
        let directory = self.storage.tuple_mark_writer(&table.tuple_versions)?;
        let mut remaining = 0_u64;
        let mut pruned = |location| {
            control.check()?;
            let gone = matches!(
                directory.read_record(namespace, location, control)?,
                None | Some(uqa_storage::mvcc::TupleVersionRecord::Dead)
            );
            if !gone {
                remaining += 1;
            }
            Ok(gone)
        };
        match &table.tuple_versions {
            TableTupleVersions::Memory(_) => {
                let retained = table.heap_retirements.read().capture(control)?;
                for (&location, _) in retained.iter() {
                    if pruned(location)? {
                        table
                            .heap_retirements
                            .write_with_control(control)?
                            .remove(location)?;
                    }
                }
                Ok(())
            }
            TableTupleVersions::Persistent { .. } => {
                let catalog = self.storage.catalog.as_deref().ok_or_else(|| {
                    StorageBackendError::Other("persistent table has no catalog session".into())
                })?;
                uqa_storage::mvcc::HeapRetirementKeys::for_table(namespace)
                    .reclaim(catalog, control, pruned)
            }
        }?;
        Ok(remaining)
    }

    /// A rollback can reattach this generation after its table binding has disappeared. Allocation is nontransactional. Keep the last slot including aborted writes so that the restored session cannot reuse their addresses.
    pub(crate) fn detach_heap_generation(
        &self,
        table: &crate::TableState,
        replacement: Option<super::HeapReplacement>,
    ) -> StorageBackendResult<()> {
        let control = self.query_retention_control().map_err(|error| {
            uqa_execution::storage_errors::catalog_read_error("clear heap retirements", error)
        })?;
        match &table.tuple_versions {
            TableTupleVersions::Memory(_) => {
                table.heap_retirements.write_with_control(&control)?.clear();
            }
            TableTupleVersions::Persistent { cursor, .. } => {
                let catalog = self.storage.catalog.as_deref().ok_or_else(|| {
                    StorageBackendError::Other("persistent table has no catalog session".into())
                })?;
                let namespace = table.document_id_namespace();
                let reservation = *cursor.lock();
                if reservation.generation() == namespace.generation
                    && reservation.last().is_some()
                    && self.transaction_depth() != 0
                {
                    self.session.displaced_tuple_blocks.lock().insert_budgeted(
                        namespace,
                        reservation,
                        &self.session.query_retention,
                    )?;
                }
                // A generation-owned TRUNCATE detaches retirement evidence together with
                // the heap. Deleting each proof here would scan all previously deleted rows.
                if !matches!(replacement, Some(super::HeapReplacement::Truncate { .. }))
                    || !catalog.generation_owned_heap()
                {
                    catalog.delete_heap_retirements(
                        &uqa_storage::mvcc::HeapRetirementKeys::for_table(namespace),
                        &control,
                    )?;
                }
                if let Some(catalog) = self.serialized_tuple_catalog(table) {
                    namespace.retire_serialized_tuple_end(catalog)?;
                }
            }
        }
        Ok(())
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
    /// Number of logical tuple blocks allocated to this table generation.
    pub(crate) fn table_heap_blocks(
        &self,
        table: &crate::TableState,
        control: &StorageReadControl,
    ) -> StorageBackendResult<i64> {
        control.check()?;
        let last = match &table.tuple_versions {
            TableTupleVersions::Memory(versions) => versions
                .read()
                .allocation_end(table.document_id_namespace()),
            TableTupleVersions::Persistent { cursor, .. } => {
                self.table_identifier_allocator(table)?.tuple_location_end(
                    *cursor.lock(),
                    self.serialized_tuple_catalog(table),
                    control,
                )?
            }
        };
        Ok(last.map_or(0, |location| i64::from(location.block()) + 1))
    }

    pub(crate) fn allocate_tuple_location(
        &self,
        name: &str,
        table: &crate::TableState,
    ) -> Result<uqa_storage::TupleLocation, uqa_sql::SQLError> {
        let storage_error = |error| {
            uqa_execution::mutation::errors::identifier_storage_error(
                "allocate tuple location",
                &error,
            )
        };
        let cursor = match &table.tuple_versions {
            TableTupleVersions::Memory(versions) => {
                return versions
                    .write()
                    .allocate(table.document_id_namespace())
                    .map_err(storage_error);
            }
            TableTupleVersions::Persistent { cursor, .. } => cursor,
        };
        let Some(catalog) = self.serialized_tuple_catalog(table) else {
            return self
                .table_identifier_allocator(table)
                .map_err(storage_error)?
                .allocate_tuple_location(&mut cursor.lock(), None)
                .map_err(storage_error);
        };
        let owner = table.document_id_namespace();
        let control = self.query_retention_control()?;
        let floor = std::cell::Cell::new(
            owner
                .serialized_tuple_end(catalog, &control)
                .map_err(storage_error)?,
        );
        uqa_execution::mutation::identity::reserve_identity(
            || {
                owner
                    .next_tuple_candidate(&mut cursor.lock(), floor.get())
                    .map_err(storage_error)
            },
            |location| {
                self.reserve_storage_identity_candidate(
                    name,
                    self.row_locks.tuple_location_reservation(owner, location),
                )
            },
            |location| {
                let latest = self
                    .with_committed_identity_reader(name, |reader| {
                        owner
                            .serialized_tuple_end(reader.catalog.as_ref(), &control)
                            .map_err(storage_error)
                    })?
                    .flatten();
                floor.set(floor.get().max(latest));
                Ok(floor.get().is_some_and(|end| end >= location))
            },
            |acquisition| self.rollback_row_lock_acquisition(acquisition),
        )
    }
}

impl super::StorageContext {
    pub(crate) fn install_document<T>(
        &self,
        state: &crate::TableState,
        id: uqa_core::DocId,
        metadata: uqa_storage::DocumentMetadata,
        command: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
        control: &StorageReadControl,
        write: impl FnOnce() -> Result<T, uqa_sql::SQLError>,
    ) -> Result<T, uqa_sql::SQLError> {
        let Some(location) = metadata.tuple_location() else {
            return write();
        };
        let table = state.document_id_namespace();
        let origin = uqa_storage::mvcc::TupleVersionOrigin::from_document(id, metadata);
        let inherited = metadata.tuple_xmax();
        let error =
            |error| uqa_execution::storage_errors::storage_error("install heap tuple", &error);
        match &state.tuple_versions {
            TableTupleVersions::Memory(versions) => {
                let mut versions = versions.write_with_control(control).map_err(error)?;
                let publish = versions
                    .prepare_installation(table, location, origin, inherited)
                    .map_err(error)?;
                let result = write()?;
                publish();
                Ok(result)
            }
            TableTupleVersions::Persistent { .. } => {
                let result = write()?;
                if let Some(writer) = self
                    .backend
                    .as_deref()
                    .and_then(PersistentStorageBackend::tuple_version_marks)
                    .and_then(TupleVersionMarks::installations)
                {
                    writer
                        .install_record(table, location, origin, inherited, command, control)
                        .map_err(error)?;
                }
                Ok(result)
            }
        }
    }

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
