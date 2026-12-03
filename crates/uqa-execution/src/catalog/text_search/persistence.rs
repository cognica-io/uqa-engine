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
use uqa_sql::{
    catalog::text_search::configurations::{ConfigurationChange, Configurations},
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.text_search_configuration.v1:";

fn metadata_key(oid: u32) -> String {
    format!("{PREFIX}{oid}")
}

pub(super) fn write(
    catalog: &dyn CatalogFacade,
    oid: u32,
    change: Option<&ConfigurationChange>,
) -> Result<(), SQLError> {
    let key = metadata_key(oid);
    let result = match change {
        None => catalog.delete_metadata(&key),
        Some(ConfigurationChange::Removed) => catalog.set_metadata(&key, "null"),
        Some(ConfigurationChange::Defined(cfg)) => {
            let record = serde_json::to_string(cfg).map_err(|err| {
                SQLError::Internal(format!("serialize text search configuration: {err}"))
            })?;
            catalog.set_metadata(&key, &record)
        }
    };
    result.map_err(|err| {
        uqa_sql::catalog::errors::storage_error("persist text search configuration", &err)
    })
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &Configurations,
    committed: &Configurations,
) -> StorageBackendResult<Configurations> {
    crate::catalog::text_records::merge_private(
        catalog,
        current,
        committed,
        "text search configuration",
        |&oid| metadata_key(oid),
    )
}

fn decode(
    registry: &mut Configurations,
    name: &str,
    text: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let oid = name
        .strip_prefix(PREFIX)
        .and_then(crate::catalog::text_records::claim_oid)
        .ok_or_else(|| {
            StorageBackendError::Other("invalid text search configuration metadata key".into())
        })?;
    registry
        .read_stored(oid, text, control)
        .map_err(|err| StorageBackendError::backend("text search configuration", err))
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<Configurations> {
    let mut registry = Configurations::with_budget(memory);
    let control = ProductionControl::new(memory, cancellation, cancellation);
    for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
        decode(&mut registry, &name, &text, &control)?;
    }
    Ok(registry)
}

pub struct ConfigurationCatalogInput(ImageDecoder<Configurations, StorageBackendError>);

impl ConfigurationCatalogInput {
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
            Configurations::with_budget(control.memory()),
            |registry, row, control| decode(registry, &row.name, &row.value, control),
            move |registry| registry.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<Configurations>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
