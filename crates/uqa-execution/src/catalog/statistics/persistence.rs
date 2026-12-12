//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The qualified object name and the catalog tuple advance in the same schema transaction.

use super::super::{
    named_tuples::{self, NamedRow},
    text_records,
};
use std::num::NonZeroU32;
use uqa_core::{memory::MemoryBudget, CancellationToken, RelationIdentity};
use uqa_sql::{
    catalog::statistics::{StatisticsObject, StatisticsObjects},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{
    read_control::StorageReadControl, CatalogFacade, PersistentStorageSession, StorageBackendResult,
};

pub type StatisticsCatalogInput = named_tuples::NamedCatalogInput<StatisticsObject>;

impl NamedRow for StatisticsObject {
    type Key = RelationIdentity;
    const PREFIX: &'static str = "uqa.statistics.v1:";
    const CLASS: CatalogOidClass = CatalogOidClass::Statistics;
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
        registry: &mut StatisticsObjects,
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

pub(super) fn write(
    session: &PersistentStorageSession,
    previous: Option<&RelationIdentity>,
    replacement: Option<(&RelationIdentity, &StatisticsObject)>,
) -> Result<(), SQLError> {
    let previous = previous.map(RelationIdentity::qualified_name);
    let next = replacement.map(|(name, row)| (name.qualified_name(), row));
    named_tuples::write::<StatisticsObject>(
        session,
        previous.as_deref(),
        next.as_ref().map(|(name, row)| (name.as_str(), *row)),
    )
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &StatisticsObjects,
    committed: &StatisticsObjects,
) -> StorageBackendResult<StatisticsObjects> {
    text_records::merge_private(
        catalog,
        current,
        committed,
        StatisticsObject::CLASS.label(),
        |name| named_tuples::key::<StatisticsObject>(&name.qualified_name()),
    )
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<StatisticsObjects> {
    named_tuples::restore::<StatisticsObject>(catalog, memory, cancellation)
}
