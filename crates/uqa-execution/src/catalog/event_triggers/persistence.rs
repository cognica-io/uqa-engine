//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database event triggers use the catalog name as their durable tuple key.

pub(in crate::catalog) use super::super::named_tuples::{check_tuple_oid, named_record};
use super::super::{
    named_tuples::{self, NamedRow},
    text_records,
};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::events::{EventTriggers, StoredEventTrigger},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{CatalogFacade, PersistentStorageSession, StorageBackendResult};

pub(in crate::catalog) const CLASS: CatalogOidClass = CatalogOidClass::EventTrigger;
pub type EventTriggerCatalogInput = named_tuples::NamedCatalogInput<StoredEventTrigger>;

impl NamedRow for StoredEventTrigger {
    type Key = String;
    const PREFIX: &'static str = "uqa.event_trigger.v1:";
    const CLASS: CatalogOidClass = CLASS;
    fn valid_name(name: &str) -> bool {
        Self::valid_name(name)
    }
    fn oid(&self) -> std::num::NonZeroU32 {
        self.oid
    }
    fn encode(&self) -> Result<String, SQLError> {
        self.to_catalog_record()
    }
    fn read(
        registry: &mut EventTriggers,
        name: &str,
        record: &str,
        source: &uqa_storage::read_control::StorageReadControl,
        invoking: &CancellationToken,
    ) -> Result<std::num::NonZeroU32, SQLError> {
        let control = ProductionControl::new(source.memory(), source.cancellation(), invoking);
        registry.read_catalog_record(name, record, &control)
    }
}

fn key(name: &str) -> String {
    named_tuples::key::<StoredEventTrigger>(name)
}

pub(super) fn write(
    session: &PersistentStorageSession,
    previous: Option<&str>,
    replacement: Option<(&str, &StoredEventTrigger)>,
) -> Result<(), SQLError> {
    named_tuples::write(session, previous, replacement)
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

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<EventTriggers> {
    named_tuples::restore::<StoredEventTrigger>(catalog, memory, cancellation)
}

#[cfg(test)]
mod tests;
