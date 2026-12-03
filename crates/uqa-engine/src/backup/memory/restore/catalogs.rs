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
    backup::{MEMORY_IMAGE_CATALOG_COUNT, OPTIONAL_CATALOG_SLOT_BIT},
    memory_capture::MemoryCaptureRegistry,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

mod definitions;
use definitions::DefinitionInput;

#[cfg(test)]
mod tests;

const REQUIRED_CORE_CATALOGS: u16 = 24;

pub(super) struct CatalogInput {
    last_completed: u16,
    active_slot: Option<u16>,
    sequence: Option<SequenceCatalogInput>,
    definition: Option<DefinitionInput>,
}

pub(super) struct Destination<'a> {
    pub relation_positions: &'a uqa_core::memory::RetainedValue<
        uqa_execution::catalog::identity::tuple_heap::restoration::ImageRelationPositions,
    >,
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
            sequence: None,
            definition: None,
        }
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
        match slot {
            1..=18 | 21..=MEMORY_IMAGE_CATALOG_COUNT => {
                let mut definition = match self.definition.take() {
                    Some(definition) => definition,
                    None => DefinitionInput::new(slot, destination)?,
                };
                if !definition.advance(state, reader, destination)? {
                    self.definition = Some(definition);
                    return Ok((self, false));
                }
            }
            19 => {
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
            20 => {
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
            other if (other & OPTIONAL_CATALOG_SLOT_BIT) != 0 => {
                if !super::drain_optional_step(reader, destination.window, control)? {
                    return Ok((self, false));
                }
            }
            _ => return Err(invalid()),
        }
        control.check()?;
        self.active_slot = None;
        self.last_completed = slot;
        Ok((self, true))
    }

    pub(super) fn finish(self) -> StorageBackendResult<()> {
        if self.last_completed < REQUIRED_CORE_CATALOGS
            || self.active_slot.is_some()
            || self.sequence.is_some()
            || self.definition.is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("incomplete or unordered native catalog images".into())
}
