//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered repository input assembles unpublished native Engine state without evaluating SQL.

use super::{
    catalogs::{CatalogInput, Destination},
    input::{TableDestination, TableInput},
    resources::ResourcesInput,
};
use crate::state::{DurableCatalogState, StorageContext, TableRegistryInput};
use std::{io::Read, sync::Arc};
use uqa_analysis::AnalyzerResources;
use uqa_core::{
    image_io::ImageDecodeWindow,
    memory::{Budgeted, MemoryBudget},
};
use uqa_storage::{
    backup::{
        BackupError, BackupResult, BackupSourceStep, DecodedMemoryImageAddress,
        DecodedMemoryTableUnit, MemoryCatalogSlot, MemoryImageHeader, MemoryImageImportReader,
    },
    diskann_index::build::DiskANNTemporaryBudget,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

/// These owners are decoded but not yet a logically validated or activated database.
pub(in crate::backup) struct MemoryState {
    pub storage: StorageContext,
    pub durable: DurableCatalogState,
    pub header: MemoryImageHeader,
}

impl MemoryState {
    /// Construct a private runtime against its restored membership. The restore job owns it through catalog validation.
    pub(in crate::backup) fn assemble(
        self,
        retention: MemoryBudget,
        packages: crate::extensions::ExtensionRegistry,
        control: &StorageReadControl,
    ) -> BackupResult<crate::Engine> {
        control.check()?;
        uqa_execution::catalog::extensions::admit(
            &packages,
            &self.durable.installed_extensions.read(),
        )?;
        let counter = uqa_execution::catalog::identity::CatalogOidCounter::from_position(
            self.header.catalog_oid_position,
        )?;
        Ok(crate::Engine::from_memory_state(
            self.storage,
            self.durable,
            counter,
            self.header.namespace_tuple_end,
            self.header.relation_tuple_ends,
            retention,
            packages,
        ))
    }
}

pub(in crate::backup) struct Input<'a> {
    image: Option<MemoryImageImportReader<'a>>,
    candidate: Option<Budgeted<Box<Candidate>>>,
    resources: AnalyzerResources,
    temporary: DiskANNTemporaryBudget,
    maximum_value_bytes: usize,
    control: StorageReadControl,
}

struct Candidate {
    storage: StorageContext,
    durable: DurableCatalogState,
    catalogs: Option<CatalogInput>,
    namespace_heap: Option<
        uqa_core::memory::RetainedValue<
            uqa_execution::catalog::identity::tuple_heap::CatalogTupleHeap,
        >,
    >,
    resources: ResourcesInput,
    large_objects: super::large_objects::PageInput,
    multi_xact: Option<uqa_core::image_io::ImageDecoder<(), StorageBackendError>>,
    tables: TableRegistryInput,
    table: Option<TableInput>,
    mutations: MemoryBudget,
}

#[derive(Clone, Copy)]
struct TableDecode {
    namespace_end: Option<uqa_core::TupleLocation>,
    value_bytes: usize,
    window: ImageDecodeWindow,
}

impl<'a> Input<'a> {
    pub(in crate::backup) fn new(
        image: MemoryImageImportReader<'a>,
        resources: AnalyzerResources,
        temporary: DiskANNTemporaryBudget,
        maximum_value_bytes: usize,
        control: &StorageReadControl,
    ) -> BackupResult<Self> {
        control.check()?;
        if maximum_value_bytes == 0 {
            return Err(BackupError::Invalid("zero native image value limit"));
        }
        let memory = control.memory().reserve(size_of::<Candidate>())?;
        let storage = StorageContext::memory();
        let tables = TableRegistryInput::new(storage.memory_capture.as_ref(), control)?;
        let candidate = Candidate {
            storage,
            durable: DurableCatalogState::new(),
            catalogs: Some(CatalogInput::new()),
            namespace_heap: None,
            resources: ResourcesInput::new(control.memory())?,
            large_objects: super::large_objects::PageInput::new(control.memory()),
            multi_xact: None,
            tables,
            table: None,
            mutations: MemoryBudget::new(usize::MAX),
        };
        control.check()?;
        Ok(Self {
            image: Some(image),
            candidate: Some(Budgeted::new(Box::new(candidate), memory)),
            resources,
            temporary,
            maximum_value_bytes,
            control: control.clone(),
        })
    }

    fn table_decode(&self, image: &MemoryImageImportReader<'_>, maximum: usize) -> TableDecode {
        TableDecode {
            namespace_end: image.header().and_then(|header| header.namespace_tuple_end),
            value_bytes: self.maximum_value_bytes,
            window: crate::backup::restore::input_window(maximum),
        }
    }

    /// Advance repository input or the active native image component within the requested window.
    pub(in crate::backup) fn advance(
        &mut self,
        maximum_object_bytes: usize,
    ) -> BackupResult<Option<MemoryState>> {
        let candidate = self.candidate.take().ok_or(BackupError::Finished)?;
        let mut image = self.image.take().ok_or(BackupError::Finished)?;
        self.control.check()?;
        let candidate = match image.advance(maximum_object_bytes)? {
            BackupSourceStep::Pending => candidate,
            BackupSourceStep::Unit => {
                let decode = self.table_decode(&image, maximum_object_bytes);
                let mut retained = None;
                image.decode_current_step(|unit, reader| {
                    let mut complete = false;
                    retained = Some(candidate.try_map(|candidate| {
                        candidate
                            .read(
                                unit.address,
                                reader,
                                &self.resources,
                                &self.temporary,
                                decode,
                                &self.control,
                            )
                            .map(|(candidate, finished)| {
                                complete = finished;
                                Box::new(candidate)
                            })
                    })?);
                    Ok(complete.then_some(()))
                })?;
                retained.expect("successful native step retains its candidate")
            }
            BackupSourceStep::Complete => {
                if candidate.needs_table_finish() {
                    let decode = self.table_decode(&image, maximum_object_bytes);
                    let mut finished_table = false;
                    let candidate = candidate.try_map(|candidate| {
                        candidate
                            .advance_table_finish(
                                &self.resources,
                                &self.temporary,
                                decode,
                                &self.control,
                            )
                            .map(|(candidate, done)| {
                                finished_table = done;
                                Box::new(candidate)
                            })
                    })?;
                    if !finished_table {
                        self.candidate = Some(candidate);
                        self.image = Some(image);
                        return Ok(None);
                    }
                    let header = image
                        .header()
                        .ok_or(BackupError::Invalid("missing native image header"))?;
                    let (candidate, _memory) = candidate.into_parts();
                    return Ok(Some(candidate.finish(header, &self.control)?));
                }
                let header = image
                    .header()
                    .ok_or(BackupError::Invalid("missing native image header"))?;
                let (candidate, _memory) = candidate.into_parts();
                return Ok(Some(candidate.finish(header, &self.control)?));
            }
        };
        self.candidate = Some(candidate);
        self.image = Some(image);
        Ok(None)
    }
}

impl Candidate {
    fn finish_catalogs(&mut self) -> StorageBackendResult<()> {
        if let Some(catalogs) = self.catalogs.take() {
            let (progress, journal) = catalogs.finish()?;
            *self
                .storage
                .memory_prepared
                .as_deref()
                .expect("private memory journal")
                .write() = journal;
            *self
                .storage
                .memory_origin_log
                .as_deref()
                .expect("private memory destination")
                .write() = progress;
        }
        Ok(())
    }

    fn read(
        mut self,
        address: &DecodedMemoryImageAddress,
        reader: &mut dyn Read,
        resources: &AnalyzerResources,
        temporary: &DiskANNTemporaryBudget,
        decode: TableDecode,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Self, bool)> {
        if let DecodedMemoryImageAddress::Catalog(slot) = address {
            let complete = self.read_catalog(*slot, reader, decode, control)?;
            return Ok((self, complete));
        }
        self.finish_catalogs()?;
        match address {
            DecodedMemoryImageAddress::MultiXact(id) => {
                let input = match self.multi_xact.as_mut() {
                    Some(input) => input,
                    None => self.multi_xact.insert(
                        self.storage
                            .memory_multi_xacts
                            .as_ref()
                            .expect("private memory destination")
                            .image_input(*id, control)?,
                    ),
                };
                let complete = input.advance(reader, decode.window)?.is_some();
                if complete {
                    self.multi_xact = None;
                }
                Ok((self, complete))
            }
            DecodedMemoryImageAddress::LargeObjectPage { oid, page } => {
                let complete = self.large_objects.read(
                    (*oid, *page),
                    reader,
                    &self.durable.large_objects.read(),
                    decode.window,
                    decode.value_bytes,
                    control,
                )?;
                Ok((self, complete))
            }
            DecodedMemoryImageAddress::FieldAnalyzer { .. }
            | DecodedMemoryImageAddress::Resource { .. } => {
                let (resources, complete) = self.resources.read(
                    address,
                    reader,
                    resources,
                    &self.mutations,
                    decode.window,
                    control,
                )?;
                self.resources = resources;
                Ok((self, complete))
            }
            DecodedMemoryImageAddress::Table { unit, .. } => {
                let destination = TableDestination {
                    state: &self.storage,
                    fields: self.resources.fields()?,
                    resources,
                    maximum_value_bytes: decode.value_bytes,
                    window: decode.window,
                    temporary,
                };
                if matches!(unit, DecodedMemoryTableUnit::Metadata(0))
                    && !self.table.as_ref().is_some_and(TableInput::reading_header)
                {
                    if let Some(mut table) = self.table.take() {
                        let was_ready = table.is_ready();
                        if let Some((name, table)) = table.advance_finish(&destination, control)? {
                            self.tables = self.tables.add_table(name, table)?;
                            if !was_ready {
                                return Ok((self, false));
                            }
                        } else {
                            self.table = Some(table);
                            return Ok((self, false));
                        }
                    }
                    self.table = Some(TableInput::start(address, control)?);
                }
                let (table, complete) = self.table.take().ok_or_else(invalid)?.read(
                    unit,
                    reader,
                    &destination,
                    control,
                )?;
                self.table = Some(table);
                Ok((self, complete))
            }
            _ => Err(invalid()),
        }
    }

    fn read_catalog(
        &mut self,
        slot: u16,
        reader: &mut dyn Read,
        decode: TableDecode,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let registry = self
            .storage
            .memory_capture
            .as_ref()
            .expect("private memory destination");
        if slot == MemoryCatalogSlot::Schemas.number() && self.namespace_heap.is_none() {
            let heap = uqa_execution::catalog::identity::tuple_heap::CatalogTupleHeap::new(
                uqa_sql::catalog::SystemRelation::Projected(
                    uqa_sql::catalog::VirtualRelation::PgNamespace,
                ),
                decode.namespace_end,
            );
            self.namespace_heap = Some(uqa_core::memory::RetainedValue::with_budget(
                heap,
                control.memory(),
            )?);
        }
        let (catalogs, complete) = self.catalogs.take().ok_or_else(invalid)?.read_step(
            &mut self.durable,
            slot,
            reader,
            &Destination {
                namespace_heap: self.namespace_heap.as_ref(),
                namespace_end: decode.namespace_end,
                registry,
                mutations: &self.mutations,
                control,
                window: decode.window,
            },
        )?;
        self.catalogs = Some(catalogs);
        Ok(complete)
    }

    fn needs_table_finish(&self) -> bool {
        self.table.is_some()
    }

    fn advance_table_finish(
        mut self,
        resources: &AnalyzerResources,
        temporary: &DiskANNTemporaryBudget,
        decode: TableDecode,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Self, bool)> {
        let Some(mut table) = self.table.take() else {
            return Ok((self, true));
        };
        let destination = TableDestination {
            state: &self.storage,
            fields: self.resources.fields()?,
            resources,
            maximum_value_bytes: decode.value_bytes,
            window: decode.window,
            temporary,
        };
        if let Some((name, table)) = table.advance_finish(&destination, control)? {
            self.tables = self.tables.add_table(name, table)?;
            Ok((self, true))
        } else {
            self.table = Some(table);
            Ok((self, false))
        }
    }

    fn finish(
        mut self,
        mut header: MemoryImageHeader,
        control: &StorageReadControl,
    ) -> StorageBackendResult<MemoryState> {
        self.finish_catalogs()?;
        if let Some(table) = self.table {
            let (name, table) = table.finish(&self.storage, control)?;
            self.tables = self.tables.add_table(name, table)?;
        }
        self.resources.finish(
            &mut self.durable,
            self.storage
                .memory_capture
                .as_ref()
                .expect("private memory destination"),
            &self.mutations,
            control,
        )?;
        self.large_objects.finish(
            &mut self.durable,
            self.storage
                .memory_capture
                .as_ref()
                .expect("private memory destination"),
            &self.mutations,
            control,
        )?;
        self.storage.tables = Arc::new(self.tables.finish()?);
        control.check()?;
        header.namespace_tuple_end = self
            .namespace_heap
            .as_ref()
            .and_then(|heap| heap.allocation_end());
        Ok(MemoryState {
            storage: self.storage,
            durable: self.durable,
            header,
        })
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("unexpected native database component".into())
}

#[cfg(test)]
mod tests;
