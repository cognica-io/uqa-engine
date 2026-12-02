//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persist each mapping under its unique server and role key in the catalog transaction.

use uqa_sql::{
    catalog::{
        foreign_server::{ForeignServerReference, ForeignServers},
        foreign_user_mapping::{UserMapping, UserMappingKey, UserMappings},
        roles::RoleIdentity,
    },
    SQLError,
};
use uqa_storage::{CatalogFacade, StorageBackendError, StorageBackendResult};

const PREFIX: &str = "uqa.foreign_user_mapping.v1:";

fn metadata_key(key: &UserMappingKey) -> String {
    format!(
        "{PREFIX}{}:{}",
        key.server.oid,
        key.role.map_or(0, |role| role.oid)
    )
}

#[derive(serde::Serialize)]
struct Stored<'a> {
    server: ForeignServerReference,
    role: Option<RoleIdentity>,
    #[serde(flatten)]
    mapping: &'a UserMapping,
}

pub(crate) fn publish(
    registry: &dyn crate::schema::foreign_creation::ForeignCreationRegistry,
    catalog: Option<&dyn CatalogFacade>,
    changes: &dyn crate::schema::publication::dependencies::CatalogPublicationChanges,
    key: UserMappingKey,
    next: Option<UserMapping>,
    check: impl FnOnce(Option<&UserMapping>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut registry = registry.user_mappings_write();
    check(registry.get(&key))?;
    let mut mappings = registry.clone();
    if let Some(mapping) = next {
        mappings.insert(key, mapping)?;
    } else {
        mappings.remove(&key)?;
    }
    if let Some(catalog) = catalog {
        write(catalog, key, mappings.get(&key))?;
    }
    **registry = mappings;
    drop(registry);
    changes.catalog_registry_changed();
    Ok(())
}

fn write(
    catalog: &dyn CatalogFacade,
    key: UserMappingKey,
    mapping: Option<&UserMapping>,
) -> Result<(), SQLError> {
    let name = metadata_key(&key);
    let result = if let Some(mapping) = mapping {
        let text = serde_json::to_string(&Stored {
            server: key.server,
            role: key.role,
            mapping,
        })
        .map_err(|error| SQLError::Internal(format!("serialize user mapping: {error}")))?;
        catalog.set_metadata(&name, &text)
    } else {
        catalog.delete_metadata(&name)
    };
    result.map_err(|error| uqa_sql::catalog::errors::storage_error("persist user mapping", &error))
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &UserMappings,
    committed: &UserMappings,
) -> StorageBackendResult<UserMappings> {
    crate::catalog::text_records::merge_private(
        catalog,
        current,
        committed,
        "foreign user mappings",
        metadata_key,
    )
}

pub(super) fn restore(
    catalog: &dyn CatalogFacade,
    context: &super::restoration::ForeignRestoreContext<'_>,
    servers: &ForeignServers,
) -> StorageBackendResult<UserMappings> {
    let budget = context.registry.user_mappings().budget().clone();
    let cancellation = context.cancellation;
    let mut mappings = UserMappings::with_budget(&budget);
    let control = uqa_core::memory::ProductionControl::new(&budget, cancellation, cancellation);
    for (name, text) in catalog.metadata_with_prefix(PREFIX)? {
        let key = mappings
            .read_stored(&text, &control)
            .map_err(|error| StorageBackendError::backend("foreign user mapping", error))?;
        if metadata_key(&key) != name {
            return Err(StorageBackendError::Other(
                "invalid user mapping metadata key".into(),
            ));
        }
    }
    mappings
        .validate_references(servers, &context.roles.role_definitions(), cancellation)
        .map_err(|error| StorageBackendError::backend("foreign user mapping", error))?;
    Ok(mappings)
}
