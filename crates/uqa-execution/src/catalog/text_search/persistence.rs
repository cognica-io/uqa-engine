//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store configuration replacements and the removal of installed definitions in the catalog transaction.

use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::catalog::dependencies::ObjectAddress;
use uqa_sql::{
    catalog::text_search::definitions::{TextSearchChange, TextSearchDefinitions},
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.text_search.v1:";

fn metadata_key(address: ObjectAddress) -> String {
    format!("{PREFIX}{}:{}", address.class_id, address.object_id)
}

pub(super) fn write(
    catalog: &dyn CatalogFacade,
    address: ObjectAddress,
    change: Option<&TextSearchChange>,
) -> Result<(), SQLError> {
    let key = metadata_key(address);
    let result = match change {
        None => catalog.delete_metadata(&key),
        Some(TextSearchChange::Removed) => catalog.set_metadata(&key, "null"),
        Some(TextSearchChange::Configuration(cfg)) => {
            let record = serde_json::to_string(cfg).map_err(|err| {
                SQLError::Internal(format!("serialize text search configuration: {err}"))
            })?;
            catalog.set_metadata(&key, &record)
        }
    };
    result
        .map_err(|err| uqa_sql::catalog::errors::storage_error("persist text search object", &err))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &TextSearchDefinitions,
    committed: &TextSearchDefinitions,
) -> StorageBackendResult<TextSearchDefinitions> {
    crate::catalog::text_records::merge_private(
        catalog,
        current,
        committed,
        "text search",
        |&address| metadata_key(address),
    )
}

fn decode(
    registry: &mut TextSearchDefinitions,
    name: &str,
    text: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let key = name
        .strip_prefix(PREFIX)
        .and_then(|key| key.split_once(':'))
        .and_then(|(class, oid)| {
            Some(ObjectAddress::whole(
                crate::catalog::text_records::claim_oid(class)?,
                crate::catalog::text_records::claim_oid(oid)?,
            ))
        })
        .ok_or_else(|| StorageBackendError::Other("invalid text search metadata key".into()))?;
    registry
        .read_stored(key, text, control)
        .map_err(|err| StorageBackendError::backend("text search", err))
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<TextSearchDefinitions> {
    let mut registry = TextSearchDefinitions::with_budget(memory);
    let control = ProductionControl::new(memory, cancellation, cancellation);
    for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
        decode(&mut registry, &name, &text, &control)?;
    }
    Ok(registry)
}

pub struct TextSearchCatalogInput(ImageDecoder<TextSearchDefinitions, StorageBackendError>);

impl TextSearchCatalogInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mutations = mutations.clone();
        Ok(Self(crate::catalog::text_records::decode_rows(
            catalog,
            PREFIX,
            limits,
            control,
            TextSearchDefinitions::with_budget(control.memory()),
            |registry, row, control| decode(registry, &row.name, &row.value, control),
            move |registry| registry.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<TextSearchDefinitions>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
