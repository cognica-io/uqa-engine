//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Routine registry snapshots, retained write guards, and durable publication.

pub(crate) mod encoding;
pub mod input;
pub(super) mod publication;
pub(super) mod revision;
mod values;
use uqa_sql::catalog::roles::RoleDefinitions;
pub(crate) use values::complete_shell_signatures;
pub use values::rewrite_composite_constants;

use std::ops::DerefMut;
use uqa_core::memory::RetainedValue;
use uqa_sql::{routines::lifecycle::RoutineRegistry, SQLError};

pub type RoutineRegistryWrite<'a> = Box<dyn DerefMut<Target = RoutineRegistry> + 'a>;
pub trait RoutineRegistryState {
    fn routine_snapshot(&self) -> RoutineRegistry;
    fn routines_write(&self) -> RoutineRegistryWrite<'_>;
}
pub trait RoutineRegistryPublication {
    fn persist_routine_definitions(&self, registry: &RoutineRegistry) -> Result<(), SQLError>;
}

#[derive(Clone, Copy)]
pub struct RoutineMutationContext<'a> {
    pub writer: &'a dyn crate::schema::namespaces::SchemaStatementWriter,
    pub names: &'a dyn uqa_sql::routines::lifecycle::names::RoutineNameCatalog,
    pub roles: &'a dyn crate::catalog::security::roles::RoleCatalogGuards,
    pub registry: &'a dyn RoutineRegistryState,
    pub publication: &'a dyn RoutineRegistryPublication,
    pub changes: &'a dyn crate::schema::namespaces::NamespaceCatalogChanges,
}

use std::collections::BTreeMap;
use uqa_sql::ast::CreateFunction;

pub const FUNCTIONS_METADATA_KEY: &str = "sql_functions_json";

/// Select one complete metadata record so committed refresh cannot discard private routine definitions or ACL changes.
pub fn merge_private(
    catalog: Option<&dyn uqa_storage::CatalogFacade>,
    current: &RetainedValue<RoutineRegistry>,
    committed: RetainedValue<RoutineRegistry>,
    roles: &RoleDefinitions,
    temporary_schema: &str,
) -> uqa_storage::StorageBackendResult<RetainedValue<RoutineRegistry>> {
    let mut registry = if catalog.map_or(Ok(false), |catalog| {
        catalog.metadata_has_private_changes(FUNCTIONS_METADATA_KEY)
    })? {
        RetainedValue::clone(current)
    } else {
        committed
    };
    for (name, overloads) in current.iter().filter(|(name, _)| {
        uqa_sql::schema::namespaces::removal::routine_name_occupies_schema(name, temporary_schema)
    }) {
        RetainedValue::make_mut(&mut registry)
            .insert(name.clone(), overloads.clone())
            .map_err(|error| {
                uqa_storage::StorageBackendError::backend(
                    "retain temporary routine definitions",
                    error,
                )
            })?;
    }
    for function in registry.values().flatten() {
        uqa_sql::routines::security::binding::validate_routine_authority(&function.def, roles)
            .map_err(|error| uqa_storage::StorageBackendError::Other(error.to_string()))?;
    }
    Ok(registry)
}

pub fn persist_sql_functions_snapshot(
    catalog: Option<&dyn uqa_storage::CatalogFacade>,
    registry: &uqa_sql::routines::registry::RoutineRegistry,
) -> Result<(), SQLError> {
    for function in registry.values().flatten() {
        uqa_sql::routines::security::binding::validate_routine_authority_identities(&function.def)?;
    }
    let Some(catalog) = catalog else {
        return Ok(());
    };
    let defs: BTreeMap<String, Vec<CreateFunction>> = registry
        .iter()
        .filter(|(name, _)| !temporary_routine_name(name))
        .map(|(name, overloads)| {
            (
                name.clone(),
                overloads
                    .iter()
                    .map(|function| function.def.clone())
                    .collect(),
            )
        })
        .collect();
    let json = encoding::encode(defs)
        .map_err(|err| SQLError::Internal(format!("serialize function catalog: {err}")))?;
    catalog
        .set_metadata(FUNCTIONS_METADATA_KEY, &json)
        .map_err(|err| SQLError::Internal(format!("persist function catalog: {err}")))
}

pub(crate) fn temporary_routine_name(name: &str) -> bool {
    uqa_core::RelationIdentity::from_legacy_name(name).is_ok_and(|identity| {
        uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(&identity.schema)
    })
}

pub(super) fn temporary_snapshot(registry: &RoutineRegistry) -> RoutineRegistry {
    registry.temporary_only()
}
