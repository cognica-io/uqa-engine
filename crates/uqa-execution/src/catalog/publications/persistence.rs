//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication names are durable tuple keys. Table and schema memberships belong to the same row.

use super::super::{
    named_tuples::{self, NamedRow},
    text_records,
};
use std::num::NonZeroU32;
use uqa_core::{memory::MemoryBudget, CancellationToken};
use uqa_sql::{
    catalog::publications::{Publications, StoredPublication},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{read_control::StorageReadControl, CatalogFacade, StorageBackendResult};

pub type PublicationCatalogInput = named_tuples::NamedCatalogInput<StoredPublication>;

impl NamedRow for StoredPublication {
    type Key = String;
    const PREFIX: &'static str = "uqa.publication.v1:";
    const CLASS: CatalogOidClass = CatalogOidClass::Publication;
    fn valid_name(name: &str) -> bool {
        Self::valid_name(name)
    }
    fn oid(&self) -> NonZeroU32 {
        self.oid
    }
    fn encode(&self) -> Result<String, SQLError> {
        self.to_catalog_record()
    }
    fn read(
        registry: &mut Publications,
        name: &str,
        record: &str,
        source: &StorageReadControl,
        invoking: &CancellationToken,
    ) -> Result<NonZeroU32, SQLError> {
        registry.read_catalog_record(
            name,
            record,
            source.memory(),
            source.cancellation(),
            invoking,
        )
    }
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &Publications,
    committed: &Publications,
) -> StorageBackendResult<Publications> {
    text_records::merge_private(
        catalog,
        current,
        committed,
        StoredPublication::CLASS.label(),
        |name| named_tuples::key::<StoredPublication>(name),
    )
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<Publications> {
    named_tuples::restore::<StoredPublication>(catalog, memory, cancellation)
}
