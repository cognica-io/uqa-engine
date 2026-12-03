//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An unpublished table moves once from definition input to evaluated native data.

use super::{
    assemble,
    metadata::{header, Metadata, MetadataInput},
};
use crate::{state::StorageContext, TableState};
use std::{io::Read, sync::Arc};
use uqa_analysis::AnalyzerResources;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder, ImageFieldLayout},
    memory::{Budgeted, ProductionControl},
    RelationIdentity, RelationName, RelationReference,
};
use uqa_execution::catalog::table_image::MemoryTableDataInput;
use uqa_storage::{
    analyzer_binding::registry::FieldAnalyzerCatalog,
    backup::{DecodedMemoryImageAddress, DecodedMemoryTableUnit},
    diskann_index::build::DiskANNTemporaryBudget,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

mod preparation;
use preparation::Prepared;

pub(super) struct TableDestination<'a> {
    pub positions: &'a uqa_core::memory::RetainedValue<
        uqa_execution::catalog::identity::tuple_heap::restoration::ImageRelationPositions,
    >,
    pub state: &'a StorageContext,
    pub fields: &'a FieldAnalyzerCatalog,
    pub resources: &'a AnalyzerResources,
    pub maximum_value_bytes: usize,
    pub window: ImageDecodeWindow,
    pub temporary: &'a DiskANNTemporaryBudget,
}

enum Stage {
    Header {
        name: Budgeted<RelationIdentity>,
        input: ImageDecoder<Budgeted<header::Header>, StorageBackendError>,
    },
    Metadata {
        name: Budgeted<RelationIdentity>,
        input: MetadataInput,
    },
    Preparing(ImageDecoder<Prepared, StorageBackendError>),
    Data(Prepared),
    Retired,
}

pub(super) struct TableInput {
    stage: Stage,
}

impl TableInput {
    pub(super) fn start(
        address: &DecodedMemoryImageAddress,
        layout: ImageFieldLayout,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let DecodedMemoryImageAddress::Table {
            schema,
            relation,
            object,
            generation,
            unit: DecodedMemoryTableUnit::Metadata(0),
        } = address
        else {
            return Err(invalid());
        };
        let production = ProductionControl::new(
            control.memory(),
            control.cancellation(),
            control.cancellation(),
        );
        let name = RelationReference {
            schema: Some(RelationName::decoded(schema)),
            name: RelationName::decoded(relation),
        }
        .identity_with_control(RelationName::decoded("public"), &production)?
        .into_budgeted()
        .expect("table input identity allowance");
        Ok(Self {
            stage: Stage::Header {
                name,
                input: header::input(*object, *generation, layout, control)?,
            },
        })
    }

    pub(super) fn reading_header(&self) -> bool {
        matches!(self.stage, Stage::Header { .. })
    }

    pub(super) fn is_ready(&self) -> bool {
        matches!(self.stage, Stage::Data(_))
    }

    /// The ordered image owner admits table identity and component membership. This consuming transition admits native payloads and registrations; no partially decoded table enters the destination registry.
    pub(super) fn read(
        self,
        unit: &DecodedMemoryTableUnit,
        reader: &mut dyn Read,
        destination: &TableDestination<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Self, bool)> {
        control.check()?;
        let stage = match self.stage {
            Stage::Header { name, mut input } => {
                if !matches!(unit, DecodedMemoryTableUnit::Metadata(0)) {
                    return Err(invalid());
                }
                let Some(header) = input.advance(reader, destination.window)? else {
                    return Ok((
                        Self {
                            stage: Stage::Header { name, input },
                        },
                        false,
                    ));
                };
                Stage::Metadata {
                    name,
                    input: MetadataInput::new(header),
                }
            }
            Stage::Metadata {
                name,
                input: metadata,
            } => {
                if let DecodedMemoryTableUnit::Metadata(slot) = unit {
                    let (metadata, complete) =
                        metadata.read(*slot, reader, destination.window, control)?;
                    return Ok((
                        Self {
                            stage: Stage::Metadata {
                                name,
                                input: metadata,
                            },
                        },
                        complete,
                    ));
                }
                let metadata = metadata.finish(control)?;
                let mut prep = preparation::input(name, metadata, destination, control)?;
                let mut empty = std::io::empty();
                let next = match prep.advance(&mut empty, destination.window)? {
                    Some(prepared) => Stage::Data(prepared),
                    None => Stage::Preparing(prep),
                };
                return Ok((Self { stage: next }, false));
            }
            Stage::Preparing(mut input) => {
                if matches!(unit, DecodedMemoryTableUnit::Metadata(_)) {
                    return Err(invalid());
                }
                let mut empty = std::io::empty();
                let next = match input.advance(&mut empty, destination.window)? {
                    Some(prepared) => Stage::Data(prepared),
                    None => Stage::Preparing(input),
                };
                return Ok((Self { stage: next }, false));
            }
            Stage::Data(mut prepared) => {
                let mut complete = false;
                prepared.data = prepared.data.try_map(|data| {
                    let (data, done) = data.advance(unit, reader, destination.window)?;
                    complete = done;
                    Ok::<_, StorageBackendError>(Box::new(data))
                })?;
                return Ok((
                    Self {
                        stage: Stage::Data(prepared),
                    },
                    complete,
                ));
            }
            Stage::Retired => return Err(invalid()),
        };
        control.check()?;
        Ok((Self { stage }, true))
    }

    /// Finish table preparation (for empty tables that had no data units) within the caller's bounded decode window, then assemble the unpublished table.
    pub(super) fn advance_finish(
        &mut self,
        destination: &TableDestination<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<(Budgeted<RelationIdentity>, Arc<TableState>)>> {
        let stage = std::mem::replace(&mut self.stage, Stage::Retired);
        control.check()?;
        let prepared = match stage {
            Stage::Header { .. } | Stage::Retired => return Err(invalid()),
            Stage::Metadata { name, input } => {
                let metadata = input.finish(control)?;
                let mut prep = preparation::input(name, metadata, destination, control)?;
                let mut empty = std::io::empty();
                let Some(prepared) = prep.advance(&mut empty, destination.window)? else {
                    self.stage = Stage::Preparing(prep);
                    return Ok(None);
                };
                prepared
            }
            Stage::Preparing(mut input) => {
                let mut empty = std::io::empty();
                let Some(prepared) = input.advance(&mut empty, destination.window)? else {
                    self.stage = Stage::Preparing(input);
                    return Ok(None);
                };
                prepared
            }
            Stage::Data(prepared) => prepared,
        };
        let (data, _memory) = prepared.data.into_parts();
        let table = assemble(
            destination.state,
            prepared.metadata,
            data.finish()?,
            control,
        )?;
        Ok(Some((prepared.name, table)))
    }

    pub(super) fn finish(
        self,
        state: &StorageContext,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Budgeted<RelationIdentity>, Arc<TableState>)> {
        let Stage::Data(Prepared {
            name,
            metadata,
            data,
        }) = self.stage
        else {
            return Err(invalid());
        };
        let (data, _memory) = data.into_parts();
        let table = assemble(state, metadata, data.finish()?, control)?;
        Ok((name, table))
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("table image ended or supplied data before its definitions".into())
}
