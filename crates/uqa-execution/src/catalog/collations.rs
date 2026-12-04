//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persist individual collation OIDs in the catalog transaction and recover their committed definitions.

use super::text_records;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::collations::registry::{CollationChange, CollationDefinitions},
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

mod lifecycle;
pub use lifecycle::{CollationContext, CollationTransactions};

/// Access the session's private definitions and publish their generation within the catalog transaction.
pub trait CollationPublication {
    fn collation_definitions(&self) -> CollationDefinitions;
    fn collation_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn publish_collation_definitions(&self, next: CollationDefinitions);
}

fn publish(
    publication: &dyn CollationPublication,
    next: CollationDefinitions,
    oid: u32,
    temporary: bool,
) -> Result<(), SQLError> {
    if let Some(catalog) = publication.collation_catalog().filter(|_| !temporary) {
        write(catalog, oid, next.get(&oid))?;
    }
    publication.publish_collation_definitions(next);
    Ok(())
}

pub(crate) fn remove(publication: &dyn CollationPublication, oid: u32) -> Result<(), SQLError> {
    let mut next = publication.collation_definitions();
    let Some(entry) = next.collation(oid) else {
        return Ok(());
    };
    let temporary = uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(entry.schema);
    if uqa_sql::catalog::collations::system_collation(i64::from(oid)).is_some() {
        next.insert(oid, CollationChange::Removed)?;
    } else {
        next.remove(&oid)?;
    }
    publish(publication, next, oid, temporary)
}

const PREFIX: &str = "uqa.collation.v1:";

fn metadata_key(oid: u32) -> String {
    format!("{PREFIX}{oid}")
}

pub fn write(
    catalog: &dyn CatalogFacade,
    oid: u32,
    change: Option<&CollationChange>,
) -> Result<(), SQLError> {
    let key = metadata_key(oid);
    let result = match change {
        None => catalog.delete_metadata(&key),
        Some(CollationChange::Removed) => catalog.set_metadata(&key, "null"),
        Some(CollationChange::Defined(declaration)) => {
            let value = serde_json::to_string(declaration)
                .map_err(|error| SQLError::Internal(format!("serialize collation: {error}")))?;
            catalog.set_metadata(&key, &value)
        }
    };
    result.map_err(|error| uqa_sql::catalog::errors::storage_error("persist collation", &error))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &CollationDefinitions,
    committed: &CollationDefinitions,
) -> StorageBackendResult<CollationDefinitions> {
    text_records::merge_private(catalog, current, committed, "collation", |&oid| {
        metadata_key(oid)
    })
}

fn read(
    registry: &mut CollationDefinitions,
    name: &str,
    value: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let oid = name
        .strip_prefix(PREFIX)
        .and_then(text_records::claim_oid)
        .ok_or_else(|| StorageBackendError::Other("invalid collation metadata key".into()))?;
    registry
        .read_stored(oid, value, control)
        .map_err(|error| StorageBackendError::backend("collation", error))
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<CollationDefinitions> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut registry = CollationDefinitions::with_budget(memory);
    for (name, value) in catalog.metadata_with_prefix(PREFIX)? {
        read(&mut registry, &name, &value, &control)?;
    }
    Ok(registry)
}

pub struct CollationCatalogInput(ImageDecoder<CollationDefinitions, StorageBackendError>);

impl CollationCatalogInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mutations = mutations.clone();
        Ok(Self(text_records::decode_rows(
            catalog,
            PREFIX,
            limits,
            control,
            CollationDefinitions::with_budget(control.memory()),
            |registry, row, control| read(registry, &row.name, &row.value, control),
            move |registry| registry.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<CollationDefinitions>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
