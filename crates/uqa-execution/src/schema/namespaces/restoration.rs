//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Initial schema role conversion joins the caller's complete restoration transaction.

use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::catalog::security::{BoundSchemaSecurity, SchemaSecurity};
use uqa_storage::{CatalogFacade, SchemaRow, StorageBackendError, StorageBackendResult};

mod identities;
pub mod input;
use identities::Identities;

const SECURITY_MIGRATION: &str = "schema security requires initial catalog migration";
const IDENTITY_MIGRATION: &str = "schema identity requires initial catalog migration";
const LOCATION_MIGRATION: &str = "schema tuple location requires initial catalog migration";
const BUILTIN_MIGRATION: &str = "built-in schemas require initial catalog migration";

const BUILTIN_INITIALIZED: &str = "sql_builtin_schema_catalog_initialized";

pub fn restore(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    allow_migration: bool,
) -> StorageBackendResult<SchemaRegistry> {
    let heap = crate::catalog::identity::tuple_heap::CatalogTupleHeap::new(
        uqa_sql::catalog::SystemRelation::Projected(uqa_sql::catalog::VirtualRelation::PgNamespace),
        None,
    );
    restore_with_locations(catalog, roles, allow_migration, || {
        heap.allocate(None, Some(catalog))
    })
}

/// Initial-open migration uses the same database allocator as normal namespace publication.
pub fn restore_with_locations(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    allow_migration: bool,
    mut allocate: impl FnMut() -> StorageBackendResult<uqa_core::TupleLocation>,
) -> StorageBackendResult<SchemaRegistry> {
    let mut restored = SchemaRegistry::new();
    let mut migrations = Vec::new();
    let mut identities = Identities::new(uqa_core::memory::ProductionControl::uncontrolled());
    for row in catalog.load_schema_rows()? {
        uqa_sql::schema::namespaces::validate_stored_schema_name(row.name())
            .map_err(StorageBackendError::Other)?;
        let legacy = matches!(&row, SchemaRow::Legacy(_));
        let (name, mut security) = match row {
            SchemaRow::Bound(row) => BoundSchemaSecurity::from_row(row),
            SchemaRow::Legacy(row) => {
                if !allow_migration {
                    return Err(StorageBackendError::Other(SECURITY_MIGRATION.into()));
                }
                let (name, security) = SchemaSecurity::from_row(row);
                let bound = BoundSchemaSecurity::bind(&security, roles)
                    .map_err(StorageBackendError::Other)?;
                (name, bound)
            }
        };
        security
            .validate(roles)
            .map_err(StorageBackendError::Other)?;
        let missing_identity = security.tuple.is_none();
        if missing_identity {
            if !allow_migration {
                return Err(StorageBackendError::Other(IDENTITY_MIGRATION.into()));
            }
            security.tuple = BoundSchemaSecurity::bootstrap(&name).tuple;
        }
        let tuple = security.tuple.as_mut().expect("schema identity restored");
        let missing_location = tuple.location.is_none();
        if missing_location {
            if !allow_migration {
                return Err(StorageBackendError::Other(LOCATION_MIGRATION.into()));
            }
            tuple.location = original_bootstrap_location(&name, *tuple);
        }
        identities.check(&name, *tuple)?;
        if legacy || missing_identity || missing_location {
            migrations.push(name.clone());
        }
        if restored.contains_key(&name) {
            return Err(StorageBackendError::Other(format!(
                "duplicate schema security for `{name}`"
            )));
        }
        restored
            .insert(name, security)
            .map_err(|error| StorageBackendError::backend("schema definition", error))?;
    }
    // Initialize once so a later deliberate drop or rename is not undone on reopen.
    let initialize_builtins = catalog.get_metadata(BUILTIN_INITIALIZED)?.is_none();
    if initialize_builtins {
        if !allow_migration {
            return Err(StorageBackendError::Other(BUILTIN_MIGRATION.into()));
        }
        for name in BoundSchemaSecurity::BUILTIN_NAMES {
            if restored.contains_key(name) {
                continue;
            }
            let security = BoundSchemaSecurity::builtin(name).expect("built-in schema");
            security
                .validate(roles)
                .map_err(StorageBackendError::Other)?;
            let tuple = security.tuple.expect("built-in schema identity");
            identities.check(name, tuple)?;
            migrations.push(name.to_owned());
            restored
                .insert(name.into(), security)
                .map_err(|error| StorageBackendError::backend("schema definition", error))?;
        }
    }
    // The durable allocator can write a watermark. Validate every incoming row and built-in before reserving any new slot.
    for name in &migrations {
        let tuple = restored[name.as_str()]
            .tuple
            .expect("validated namespace identity");
        if tuple.location.is_none() {
            let location = allocate()?;
            identities.record_location(name, location)?;
            restored
                .edit(name, |security| {
                    security.tuple = Some(uqa_core::catalog_schema::SchemaTupleIdentity {
                        location: Some(location),
                        ..tuple
                    });
                    Ok(())
                })
                .map_err(|error| StorageBackendError::backend("schema definition", error))?;
        }
    }
    for name in migrations {
        let row = restored[name.as_str()].row(name);
        catalog.save_schema_row(&row.into())?;
    }
    if initialize_builtins {
        catalog.set_metadata(BUILTIN_INITIALIZED, "true")?;
    }
    Ok(restored)
}

/// A private native restore uses the image's own allocation floor. Legacy rows gain their address before entering the registry, in input order.
pub fn restore_image_tuple(
    name: &str,
    tuple: Option<uqa_core::catalog_schema::SchemaTupleIdentity>,
    image_end: Option<uqa_core::TupleLocation>,
    heap: &crate::catalog::identity::tuple_heap::CatalogTupleHeap,
) -> Result<uqa_core::catalog_schema::SchemaTupleIdentity, uqa_sql::SQLError> {
    let mut tuple = tuple.unwrap_or_else(|| {
        let oid = u32::try_from(uqa_sql::catalog::oids::schema_oid(name)).expect("namespace OID");
        uqa_core::catalog_schema::SchemaTupleIdentity::initial(oid)
    });
    if let Some(address) = tuple.location {
        validate_bootstrap_slot(name, tuple, address).map_err(uqa_sql::SQLError::Internal)?;
        if address.block() != 0 && Some(address) > image_end {
            return Err(uqa_sql::SQLError::Internal(
                "namespace tuple exceeds the image allocation floor".into(),
            ));
        }
    } else {
        tuple.location = Some(match original_bootstrap_location(name, tuple) {
            Some(initial) => initial,
            None => heap.allocate(None, None).map_err(|error| {
                crate::storage_errors::storage_error("restore namespace tuple", &error)
            })?,
        });
    }
    Ok(tuple)
}

fn validate_bootstrap_slot(
    name: &str,
    tuple: uqa_core::catalog_schema::SchemaTupleIdentity,
    location: uqa_core::TupleLocation,
) -> Result<(), String> {
    if location.block() == 0 && original_bootstrap_location(name, tuple) != Some(location) {
        return Err(format!(
            "invalid bootstrap namespace tuple location for `{name}`"
        ));
    }
    Ok(())
}

/// A predecessor can claim a bootstrap slot only when it retains that original row incarnation and revision. A dropped and recreated name receives a new address.
fn original_bootstrap_location(
    name: &str,
    tuple: uqa_core::catalog_schema::SchemaTupleIdentity,
) -> Option<uqa_core::TupleLocation> {
    let location = BoundSchemaSecurity::bootstrap_location(name)?;
    let initial = uqa_core::catalog_schema::SchemaTupleIdentity::initial(
        u32::try_from(uqa_sql::catalog::oids::schema_oid(name)).expect("fixed namespace OID"),
    );
    (initial.oid == tuple.oid
        && initial.object_id == tuple.object_id
        && initial.revision == tuple.revision)
        .then_some(location)
}

#[cfg(test)]
mod tests;
