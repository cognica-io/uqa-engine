//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decoded native table owners enter the ordinary Engine state boundary before publication.

mod catalogs;
pub(in crate::backup) mod database;
mod input;
mod large_objects;
mod metadata;
mod resources;

use crate::{
    state::{StorageContext, TableContents},
    TableState,
};
use metadata::Metadata;
use std::sync::Arc;
use uqa_core::memory::Budgeted;
use uqa_execution::catalog::table_image::MemoryTableData;
use uqa_sql::{
    ast::{OnCommitAction, RelationPersistence},
    catalog::{relation_oids::RelationCatalogOids, table_definition::NativeTableConstraints},
};
use uqa_storage::{
    read_control::StorageReadControl, DocumentStore, InvertedIndex, StorageBackendError,
    StorageBackendResult,
};

pub(super) fn drain_optional_step(
    reader: &mut dyn std::io::Read,
    window: uqa_core::image_io::ImageDecodeWindow,
    control: &StorageReadControl,
) -> StorageBackendResult<bool> {
    control.check()?;
    if window.bytes == 0 || window.steps == 0 {
        return Err(StorageBackendError::Other("invalid decode window".into()));
    }
    let mut remaining = window.bytes;
    let mut scratch = [0u8; 4096];
    for _ in 0..window.steps {
        control.check()?;
        let limit = remaining.min(scratch.len());
        let read = reader
            .read(&mut scratch[..limit])
            .map_err(|error| StorageBackendError::backend("skip optional image unit", error))?;
        if read == 0 {
            return Ok(true);
        }
        remaining -= read;
        if remaining == 0 {
            break;
        }
    }
    Ok(false)
}

fn assemble(
    state: &StorageContext,
    metadata: Metadata,
    data: MemoryTableData,
    control: &StorageReadControl,
) -> StorageBackendResult<Arc<TableState>> {
    control.check()?;
    let properties = metadata.properties;
    let persistence = match properties.persistence {
        0 => RelationPersistence::Permanent,
        1 => RelationPersistence::Unlogged,
        _ => unreachable!("decoded permanent table persistence"),
    };
    let on_commit = match properties.on_commit {
        0 => OnCommitAction::PreserveRows,
        1 => OnCommitAction::DeleteRows,
        2 => OnCommitAction::Drop,
        _ => unreachable!("decoded table on-commit action"),
    };
    let memory = control.memory().reserve(size_of_val(&data.documents))?;
    let documents: Box<dyn DocumentStore> = Box::new(data.documents);
    let documents = Budgeted::new(documents, memory).into();
    let memory = control.memory().reserve(size_of_val(&data.text))?;
    let text: Box<dyn InvertedIndex> = Box::new(data.text);
    let text = Budgeted::new(text, memory).into();
    let contents = TableContents {
        object_id: properties.object_id,
        storage_generation: crate::state::TableGeneration::new(properties.storage_generation),
        security: metadata.security,
        documents,
        text,
        vectors: data.vectors,
        values: data.values,
        fts_fields: metadata.fts_fields,
        columns: metadata.columns,
        constraints: NativeTableConstraints {
            columns_declared: Some(properties.columns_declared),
            checks: metadata.checks,
            row_security: metadata.row_security,
            foreign_keys: metadata.foreign_keys,
            storage_options: metadata.storage_options,
            key_constraints: metadata.keys,
            hierarchy: metadata.hierarchy,
            persistence,
            on_commit,
            catalog_oids: properties.catalog_oids.map(|value| RelationCatalogOids {
                relation: value.relation,
                row_type: value.row_type,
                array_type: value.array_type,
                rule: value.rule,
            }),
            row_type_array_name: metadata.array_name,
            dropped_attributes: metadata.dropped,
        },
        analyzer: metadata.analyzer,
        next_id: properties.next_id,
        heap_retirements: data.heap_retirements,
        tuple_versions: crate::state::TableTupleVersions::memory(data.tuple_versions),
        maps_integer_keys: properties.maps_integer_keys,
        statistics: metadata.statistics,
        statistics_loaded: properties.statistics.loaded,
        statistics_dirty: properties.statistics.dirty,
        maintenance: metadata.maintenance,
    };
    state.table_state(contents.into_state(Some(control))?, Some(control))
}

#[cfg(test)]
mod tests;
