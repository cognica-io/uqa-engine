//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered native catalogs register their owning immutable generations in the fresh Engine.

use crate::state::{CatalogCell, CatalogGeneration, DurableCatalogState};
use std::io::Read;
use uqa_core::{image_io::ImageDecodeWindow, memory::MemoryBudget};
use uqa_execution::catalog::sequence::registry::{SequenceCatalog, SequenceCatalogInput};
use uqa_storage::{
    backup::{MemoryCatalogSlot, OPTIONAL_CATALOG_SLOT_BIT},
    memory_capture::MemoryCaptureRegistry,
    read_control::StorageReadControl,
    replication_log::ReplicationImage,
    two_phase::{JournalInput, MemoryJournal},
    StorageBackendError, StorageBackendResult,
};

mod definitions;
use definitions::DefinitionInput;

#[cfg(test)]
mod tests;

const REQUIRED_CORE_CATALOGS: u16 = MemoryCatalogSlot::ScoringParameters.number();

pub(super) struct CatalogInput {
    last_completed: u16,
    active_slot: Option<u16>,
    progress_input: Option<uqa_core::image_io::ImageDecoder<ReplicationImage, StorageBackendError>>,
    progress: ReplicationImage,
    journal_input: Option<JournalInput>,
    journal: MemoryJournal,
    sequence: Option<SequenceCatalogInput>,
    definition: Option<DefinitionInput>,
}

pub(super) struct Destination<'a> {
    pub namespace_heap: Option<
        &'a uqa_core::memory::RetainedValue<
            uqa_execution::catalog::identity::tuple_heap::CatalogTupleHeap,
        >,
    >,
    pub namespace_end: Option<uqa_core::TupleLocation>,
    pub registry: &'a MemoryCaptureRegistry,
    pub mutations: &'a MemoryBudget,
    pub control: &'a StorageReadControl,
    pub window: ImageDecodeWindow,
}

impl CatalogInput {
    pub(super) fn new() -> Self {
        Self {
            last_completed: 0,
            active_slot: None,
            progress_input: None,
            progress: ReplicationImage::default(),
            journal_input: None,
            journal: MemoryJournal::default(),
            sequence: None,
            definition: None,
        }
    }

    fn begin_slot(&mut self, slot: u16) -> StorageBackendResult<()> {
        if let Some(active) = self.active_slot {
            if slot != active {
                return Err(invalid());
            }
        } else {
            if slot == 0 || slot <= self.last_completed {
                return Err(invalid());
            }
            if self.last_completed < REQUIRED_CORE_CATALOGS && slot != self.last_completed + 1 {
                return Err(invalid());
            }
            self.active_slot = Some(slot);
        }
        Ok(())
    }

    pub(super) fn read_step(
        mut self,
        state: &mut DurableCatalogState,
        slot: u16,
        reader: &mut dyn Read,
        destination: &Destination<'_>,
    ) -> StorageBackendResult<(Self, bool)> {
        let Destination {
            registry,
            mutations,
            control,
            ..
        } = *destination;
        control.check()?;
        self.begin_slot(slot)?;
        match MemoryCatalogSlot::from_number(slot) {
            Some(MemoryCatalogSlot::PreparedTransactions) => {
                let decoder = match self.journal_input.as_mut() {
                    Some(input) => input,
                    None => self
                        .journal_input
                        .insert(JournalInput::new(control, mutations)?),
                };
                let Some(journal) = decoder.advance(reader, destination.window)? else {
                    return Ok((self, false));
                };
                self.journal = journal;
                self.journal_input = None;
            }
            Some(MemoryCatalogSlot::ReplicationOriginProgress) => {
                let decoder = match self.progress_input.as_mut() {
                    Some(input) => input,
                    None => self.progress_input.insert(ReplicationImage::image_input(
                        uqa_execution::catalog::replication_origins::progress::CAPACITY,
                        control,
                    )?),
                };
                let Some(image) = decoder.advance(reader, destination.window)? else {
                    return Ok((self, false));
                };
                self.progress = image;
                self.progress_input = None;
            }
            Some(MemoryCatalogSlot::SequenceMetadata) => {
                if self.sequence.is_none() {
                    self.sequence = Some(
                        SequenceCatalogInput::new(
                            control.memory(),
                            mutations,
                            control.cancellation(),
                        )
                        .map_err(super::metadata::sql_error)?,
                    );
                }
                if !self
                    .sequence
                    .as_mut()
                    .expect("active sequence metadata")
                    .advance_metadata(reader, destination.window)
                    .map_err(super::metadata::sql_error)?
                {
                    return Ok((self, false));
                }
            }
            Some(MemoryCatalogSlot::SequenceAuthority) => {
                let Some(value) = self
                    .sequence
                    .as_mut()
                    .ok_or_else(invalid)?
                    .advance_authority(reader, destination.window)
                    .map_err(super::metadata::sql_error)?
                else {
                    return Ok((self, false));
                };
                self.sequence = None;
                state.sequences = CatalogCell::capture_source_with_control(
                    CatalogGeneration::with_budget(value, control.memory())?,
                    registry,
                    SequenceCatalog::capture,
                    Some(control),
                )?;
            }
            Some(component) => {
                let mut definition = match self.definition.take() {
                    Some(definition) => definition,
                    None => DefinitionInput::new(component, destination)?,
                };
                if !definition.advance(state, reader, destination)? {
                    self.definition = Some(definition);
                    return Ok((self, false));
                }
            }
            None if (slot & OPTIONAL_CATALOG_SLOT_BIT) != 0 => {
                if !super::drain_optional_step(reader, destination.window, control)? {
                    return Ok((self, false));
                }
            }
            None => return Err(invalid()),
        }
        control.check()?;
        self.active_slot = None;
        self.last_completed = slot;
        Ok((self, true))
    }

    pub(super) fn finish(self) -> StorageBackendResult<(ReplicationImage, MemoryJournal)> {
        if self.last_completed < REQUIRED_CORE_CATALOGS
            || self.active_slot.is_some()
            || self.sequence.is_some()
            || self.journal_input.is_some()
            || self.progress_input.is_some()
            || self.definition.is_some()
        {
            return Err(invalid());
        }
        Ok((self.progress, self.journal))
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("incomplete or unordered native catalog images".into())
}
