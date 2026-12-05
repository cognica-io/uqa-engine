//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Versioned system ACL tuples retain incarnations; only initial restoration binds legacy names.

use super::SystemACL;
use serde::Deserialize;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::security::{BoundTableSecurity, TableACLEntry};
use uqa_storage::{StorageBackendError, StorageBackendResult};

use uqa_sql::catalog::security::system_relations::stored::StoredSystemACL;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename = "LegacySystemAcl")]
struct LegacySystemACL {
    revision: [u8; 16],
    acl: Vec<TableACLEntry>,
}

pub(super) fn encode(entry: &SystemACL<impl serde::Serialize>) -> StorageBackendResult<String> {
    Ok(serde_json::to_string(&StoredSystemACL {
        system_acl_format: if entry.location.is_some() { 2 } else { 1 },
        entry,
    })?)
}

pub(super) fn decode(
    json: &str,
    roles: &RoleDefinitions,
    allow_migration: bool,
) -> StorageBackendResult<(SystemACL, bool)> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    if value.get("system_acl_format").is_some() {
        let stored: StoredSystemACL<SystemACL> = serde_json::from_value(value)?;
        stored
            .validate_format()
            .map_err(StorageBackendError::Other)?;
        return Ok((stored.entry, false));
    }
    if !allow_migration {
        return Err(StorageBackendError::Other(
            "system ACL requires initial catalog migration".into(),
        ));
    }
    let legacy: LegacySystemACL = serde_json::from_value(value)?;
    let mut security = BoundTableSecurity::owner(uqa_sql::catalog::roles::RoleIdentity::BOOTSTRAP)
        .resolve(roles)
        .map_err(StorageBackendError::Other)?;
    security.acl = Some(legacy.acl);
    let bound = BoundTableSecurity::bind(&security, roles).map_err(StorageBackendError::Other)?;
    Ok((
        SystemACL {
            location: None,
            revision: legacy.revision,
            acl: bound.acl.expect("legacy system ACL is explicit"),
        },
        true,
    ))
}
