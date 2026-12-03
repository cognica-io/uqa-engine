//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The table lifecycle retains completed metadata while native field owners prepare writable data.

use super::{
    Budgeted, ImageDecoder, MemoryTableDataInput, Metadata, RelationIdentity, StorageBackendError,
    StorageBackendResult, StorageReadControl, TableDestination,
};
use std::sync::Arc;
use uqa_analysis::CompiledAnalyzer;
use uqa_execution::catalog::identity::tuple_heap::restoration::stored_attribute_names;
use uqa_storage::{analyzer_binding::FieldAnalyzerBinding, inverted_index::AnalyzerDefault};

type Revisions<'a> = (&'a str, Arc<CompiledAnalyzer>, Arc<CompiledAnalyzer>);

pub(super) struct Prepared {
    pub name: Budgeted<RelationIdentity>,
    pub metadata: Metadata,
    pub data: Budgeted<Box<MemoryTableDataInput>>,
}

pub(super) fn input(
    name: Budgeted<RelationIdentity>,
    mut metadata: Metadata,
    destination: &TableDestination<'_>,
    control: &StorageReadControl,
) -> StorageBackendResult<ImageDecoder<Prepared, StorageBackendError>> {
    let fields = destination.fields.clone();
    let resources = destination.resources.clone();
    let registry = destination
        .state
        .memory_capture
        .as_ref()
        .expect("private memory destination")
        .clone();
    let maximum_value_bytes = destination.maximum_value_bytes;
    let temporary = destination.temporary.clone();
    let retained = control.clone();
    let positions = destination.positions.clone();
    Ok(ImageDecoder::new(
        control.memory(),
        control.cancellation(),
        |mut reader| async move {
            let mut input = reader.input();
            let (mut security, memory) = metadata.security.into_parts();
            security
                .tuple_locations
                .restore_from(
                    stored_attribute_names(&metadata.columns, &metadata.dropped),
                    |kind, address| positions.place(kind, address),
                    &mut input,
                )
                .await
                .map_err(super::super::metadata::sql_error)?;
            metadata.security = Budgeted::new(security, memory);
            let qualified = name.qualified_name_from(&mut input).await?;
            let revisions: for<'a> fn(
                (&'a str, &FieldAnalyzerBinding),
            ) -> StorageBackendResult<Revisions<'a>> = |(field, binding)| {
                Ok((
                    field,
                    binding.index.compiled.clone(),
                    binding.search.compiled.clone(),
                ))
            };
            let fields = fields
                .durable_fields_from(&qualified, &mut input)
                .await?
                .map(revisions);
            let default =
                AnalyzerDefault::from_definition(metadata.analyzer.clone(), resources, &retained)?;
            let memory = retained
                .memory()
                .reserve(size_of::<MemoryTableDataInput>())?;
            let data = MemoryTableDataInput::new_from(
                default,
                fields,
                &registry,
                &retained,
                maximum_value_bytes,
                &temporary,
                &mut input,
            )
            .await?
            .with_tuple_locations(
                metadata.properties.storage_generation,
                metadata.properties.last_tuple_location,
            )?;
            Ok(Prepared {
                name,
                metadata,
                data: Budgeted::new(Box::new(data), memory),
            })
        },
    )?)
}
