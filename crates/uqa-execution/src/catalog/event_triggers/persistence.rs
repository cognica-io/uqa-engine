//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store event triggers by database-local SQL name in the catalog transaction.

use super::super::text_records;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::events::{EventTriggers, StoredEventTrigger},
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.event_trigger.v1:";

fn key(name: &str) -> String {
    format!("{PREFIX}{name}")
}

pub(super) fn write(
    catalog: &dyn CatalogFacade,
    name: &str,
    row: Option<&StoredEventTrigger>,
) -> Result<(), SQLError> {
    let key = key(name);
    match row {
        Some(row) => catalog.set_metadata(&key, &row.to_catalog_record()?),
        None => catalog.delete_metadata(&key),
    }
    .map_err(|err| uqa_sql::catalog::errors::storage_error("persist event trigger", &err))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &EventTriggers,
    committed: &EventTriggers,
) -> StorageBackendResult<EventTriggers> {
    text_records::merge_private(catalog, current, committed, "event trigger", |name| {
        key(name)
    })
}

struct Decoder {
    rows: EventTriggers,
    oids: BudgetedMap<u32, ()>,
}

impl Decoder {
    fn new(memory: &MemoryBudget) -> Self {
        Self {
            rows: EventTriggers::with_budget(memory),
            oids: BudgetedMap::new(memory),
        }
    }

    fn read(
        &mut self,
        name: &str,
        value: &str,
        control: &ProductionControl<'_>,
    ) -> StorageBackendResult<()> {
        let name = name
            .strip_prefix(PREFIX)
            .ok_or_else(|| StorageBackendError::Other("invalid event trigger key".into()))?;
        let oid = self
            .rows
            .read_catalog_record(name, value, control)
            .map_err(|err| StorageBackendError::backend("event trigger", err))?;
        if self.oids.insert(oid.get(), ())?.is_some() {
            return Err(StorageBackendError::Other(
                "duplicate event trigger OID".into(),
            ));
        }
        Ok(())
    }
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<EventTriggers> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut decoder = Decoder::new(memory);
    catalog.visit_metadata_with_prefix(PREFIX, &mut |name, value| {
        decoder.read(name, value, &control)
    })?;
    Ok(decoder.rows)
}

pub struct EventTriggerCatalogInput(ImageDecoder<EventTriggers, StorageBackendError>);

impl EventTriggerCatalogInput {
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
            Decoder::new(control.memory()),
            |decoder, record, control| decoder.read(&record.name, &record.value, control),
            move |decoder| decoder.rows.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<EventTriggers>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
