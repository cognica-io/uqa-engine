//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each origin has a shared catalog tuple keyed by its complete text name.

use super::super::{
    named_tuples::{self, NamedRow},
    text_records,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::replication_origins::{ReplicationOriginID, ReplicationOrigins},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{read_control::StorageReadControl, CatalogFacade, StorageBackendResult};

pub type ReplicationOriginCatalogInput = named_tuples::NamedCatalogInput<ReplicationOriginID>;

impl NamedRow for ReplicationOriginID {
    type Key = String;
    const PREFIX: &'static str = "uqa.replication_origin.v1:";
    const CLASS: CatalogOidClass = CatalogOidClass::ReplicationOrigin;

    fn valid_name(name: &str) -> bool {
        Self::valid_name(name)
    }
    fn oid(&self) -> NonZeroU32 {
        (*self).oid()
    }
    fn encode(&self) -> Result<String, SQLError> {
        Ok(self.oid().to_string())
    }
    fn read(
        registry: &mut ReplicationOrigins,
        name: &str,
        record: &str,
        source: &StorageReadControl,
        invoking: &CancellationToken,
    ) -> Result<NonZeroU32, SQLError> {
        let control = ProductionControl::new(source.memory(), source.cancellation(), invoking);
        registry.read_origin(name, record, &control)
    }
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &ReplicationOrigins,
    committed: &ReplicationOrigins,
) -> StorageBackendResult<ReplicationOrigins> {
    text_records::merge_private(
        catalog,
        current,
        committed,
        ReplicationOriginID::CLASS.label(),
        |name| named_tuples::key::<ReplicationOriginID>(name),
    )
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<ReplicationOrigins> {
    named_tuples::restore::<ReplicationOriginID>(catalog, memory, cancellation)
}
