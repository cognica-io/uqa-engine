//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store configuration replacements and the removal of installed definitions in the catalog transaction.

use uqa_core::memory::ProductionControl;
use uqa_sql::catalog::dependencies::ObjectAddress;
use uqa_sql::{
    catalog::text_search::definitions::{TextSearchChange, TextSearchDefinitions},
    SQLError,
};
use uqa_storage::{CatalogFacade, StorageBackendError, StorageBackendResult};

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

crate::catalog::text_records::address_records!(
    TextSearchDefinitions,
    TextSearchCatalogInput,
    "text search"
);
