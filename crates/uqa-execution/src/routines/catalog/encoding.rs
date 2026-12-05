//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Versioned routine authority converts legacy names only during initial restoration.

#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
use std::collections::BTreeMap;
#[cfg(test)]
use uqa_sql::catalog::roles::RoleDefinitions;
#[cfg(test)]
use uqa_sql::routines::security::binding::{
    bind_legacy_authority, validate_routine_authority, LegacyRoutineACLEntry,
};
use uqa_sql::{
    ast::CreateFunction, routines::security::binding::validate_routine_authority_identities,
};
use uqa_storage::{StorageBackendError, StorageBackendResult};

pub(super) type Definitions = BTreeMap<String, Vec<CreateFunction>>;

#[derive(Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(deny_unknown_fields)]
struct RoutineCatalog<Definitions> {
    routine_catalog_format: u32,
    definitions: Definitions,
}

pub(super) fn encode(definitions: Definitions) -> StorageBackendResult<String> {
    for definition in definitions.values().flatten() {
        validate_routine_authority_identities(definition)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        validate_object_identity(definition)?;
    }
    Ok(serde_json::to_string(&RoutineCatalog {
        routine_catalog_format: 3,
        definitions,
    })?)
}

fn validate_object_identity(definition: &CreateFunction) -> StorageBackendResult<()> {
    if let Some(error) = missing_object_identity(definition) {
        return Err(StorageBackendError::Other(error.to_string()));
    }
    Ok(())
}

pub(super) fn missing_object_identity(
    definition: &CreateFunction,
) -> Option<MissingObjectIdentity<'_>> {
    definition
        .object_id
        .is_none_or(|identity| identity == [0; 16])
        .then_some(MissingObjectIdentity(&definition.name))
}

pub(super) struct MissingObjectIdentity<'a>(pub &'a str);

impl std::fmt::Display for MissingObjectIdentity<'_> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            output,
            "routine `{}` has no catalog object identity",
            self.0
        )
    }
}

#[cfg(test)]
pub(crate) fn decode(
    json: Option<&str>,
    roles: &RoleDefinitions,
    allows_migration: bool,
) -> StorageBackendResult<(Definitions, bool)> {
    let value: serde_json::Value = json
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_else(|| serde_json::json!({}));
    let (format, mut definitions) = if value.get("routine_catalog_format").is_some() {
        let catalog: RoutineCatalog<BTreeMap<String, Vec<serde_json::Value>>> =
            serde_json::from_value(value)?;
        validate_format(catalog.routine_catalog_format)?;
        (catalog.routine_catalog_format, catalog.definitions)
    } else {
        (0, serde_json::from_value(value)?)
    };
    validate_migration(format, allows_migration)?;
    for definition in definitions.values_mut().flatten() {
        if format >= 2 {
            if definition.get("owner").is_none() || definition.get("execute_acl").is_none() {
                return Err(StorageBackendError::Other(
                    "current routine authority fields are missing".into(),
                ));
            }
        } else {
            bind_legacy_definition(definition, roles, format == 0)?;
        }
    }
    let definitions: Definitions = definitions
        .into_iter()
        .map(|(name, overloads)| {
            let overloads = overloads
                .into_iter()
                .map(serde_json::from_value)
                .collect::<Result<Vec<CreateFunction>, _>>()?;
            Ok((name, overloads))
        })
        .collect::<Result<_, serde_json::Error>>()?;
    for definition in definitions.values().flatten() {
        validate_routine_authority(definition, roles)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        if format >= 2 {
            validate_object_identity(definition)?;
        }
    }
    Ok((definitions, format != 3))
}

pub(super) fn validate_format(format: u32) -> StorageBackendResult<()> {
    if matches!(format, 1..=3) {
        return Ok(());
    }
    Err(StorageBackendError::Other(format!(
        "unknown routine catalog format {format}"
    )))
}

pub(super) fn validate_migration(format: u32, allows_migration: bool) -> StorageBackendResult<()> {
    if format == 3 || allows_migration {
        return Ok(());
    }
    Err(StorageBackendError::Other(
        "routine authority requires initial catalog migration".into(),
    ))
}

#[cfg(test)]
fn bind_legacy_definition(
    definition: &mut serde_json::Value,
    roles: &RoleDefinitions,
    implicit_owner_execute: bool,
) -> StorageBackendResult<()> {
    let object = definition.as_object_mut().ok_or_else(|| {
        StorageBackendError::Other("legacy routine definition is not an object".into())
    })?;
    let owner = object
        .get("owner")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StorageBackendError::Other("legacy routine owner is missing".into()))?;
    let acl: Option<Vec<LegacyRoutineACLEntry>> = object
        .get("execute_acl")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .flatten();
    let bound = bind_legacy_authority(owner, acl, roles, implicit_owner_execute)
        .map_err(|error| StorageBackendError::Other(error.to_string()))?;
    object.insert("owner".into(), serde_json::to_value(bound.owner)?);
    object.insert(
        "execute_acl".into(),
        serde_json::to_value(bound.execute_acl)?,
    );
    Ok(())
}

#[cfg(test)]
mod tests;
