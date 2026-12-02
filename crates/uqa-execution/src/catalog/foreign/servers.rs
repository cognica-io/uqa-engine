//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-server persistence and initial-open identity migration. Connection options remain separate from catalog metadata.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::{
    foreign_server::{validate_foreign_servers, ForeignServerDefinition, ForeignServerMetadata},
    roles::RoleIdentity,
};
use uqa_storage::{CatalogFacade, ForeignServerRow, StorageBackendError, StorageBackendResult};

const FORMAT_KEY: &str = "foreign-server-metadata-format";
// Even an empty catalog must fence readers that do not retain wrapper references.
const FORMAT_MARKER: &str = r#"{"version":2}"#;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerEnvelope {
    format_version: u32,
    metadata: ForeignServerMetadata,
}

/// The tuple written by ALTER and by dependency deletion. Reused names and equal option values can still identify different tuples.
pub(crate) struct ServerTuple {
    identity: super::ForeignServerReference,
    revision: u64,
}

impl From<&ForeignServerDefinition> for ServerTuple {
    fn from(server: &ForeignServerDefinition) -> Self {
        Self {
            identity: server.into(),
            revision: server.metadata.revision,
        }
    }
}

impl ServerTuple {
    pub(crate) fn lock(
        &self,
        name: &str,
        locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
        registry: &dyn super::reads::ForeignRegistryReads,
    ) -> Result<(), uqa_sql::SQLError> {
        use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
        use uqa_sql::{catalog::dependencies::FOREIGN_SERVER_CLASS, SQLError};
        let guard = locks.acquire_shared_catalog(
            SharedCatalogLock::Tuple {
                class_id: FOREIGN_SERVER_CLASS,
                oid: self.identity.oid,
            },
            RelationLockMode::AccessExclusive,
        )?;
        locks.refresh_shared_catalog()?;
        let servers = registry.servers();
        let current = servers
            .get(name)
            .filter(|server| super::ForeignServerReference::from(*server) == self.identity)
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "XX000".into(),
                message: "tuple concurrently deleted".into(),
            })?;
        if current.metadata.revision != self.revision {
            return Err(SQLError::Routine {
                sqlstate: "XX000".into(),
                message: "tuple concurrently updated".into(),
            });
        }
        guard.retain();
        Ok(())
    }
}

pub fn fdw_definition(server: &ForeignServerDefinition) -> uqa_fdw::ForeignServer {
    uqa_fdw::ForeignServer {
        name: server.name.clone(),
        fdw_type: server.fdw_type.clone(),
        options: server
            .options
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

pub fn catalog_row(server: &ForeignServerDefinition) -> StorageBackendResult<ForeignServerRow> {
    Ok(ForeignServerRow {
        name: server.name.clone(),
        fdw_type: server.fdw_type.clone(),
        options_json: serde_json::to_string(&server.options)?,
        metadata_json: Some(serde_json::to_string(&ServerEnvelope {
            format_version: 1,
            metadata: server.metadata.clone(),
        })?),
    })
}

/// Persist inside the caller's metadata transaction, together with its format marker.
pub fn persist(
    catalog: &dyn CatalogFacade,
    server: &ForeignServerDefinition,
) -> StorageBackendResult<()> {
    let format = catalog_format(catalog)?;
    if format == Some(1) {
        return Err(invalid(
            "foreign-server catalog requires initial-open migration",
        ));
    }
    catalog.save_foreign_server_row(&catalog_row(server)?)?;
    if format.is_none() {
        catalog.set_metadata(FORMAT_KEY, FORMAT_MARKER)?;
    }
    Ok(())
}

pub(super) struct RestoredServers {
    pub definitions: uqa_sql::catalog::foreign_server::ForeignServers,
    migrations: Vec<ForeignServerRow>,
    initialize_format: bool,
}

impl RestoredServers {
    /// Called only after all foreign definitions have passed restoration checks.
    pub(super) fn persist_migrations(
        &self,
        catalog: &dyn CatalogFacade,
    ) -> StorageBackendResult<()> {
        for row in &self.migrations {
            catalog.save_foreign_server_row(row)?;
        }
        if self.initialize_format {
            catalog.set_metadata(FORMAT_KEY, FORMAT_MARKER)?;
        }
        Ok(())
    }
}

pub(super) fn restore(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    allow_migration: bool,
) -> StorageBackendResult<RestoredServers> {
    let format = catalog_format(catalog)?;
    if format != Some(2) && !allow_migration {
        return Err(invalid(
            "foreign-server catalog requires initial-open migration",
        ));
    }
    let current = format.is_some();
    let rows = catalog.load_foreign_server_rows()?;
    let mut definitions = uqa_sql::catalog::foreign_server::ForeignServers::new();
    let mut legacy = Vec::new();
    for row in rows {
        let Some(json) = row.metadata_json.as_deref() else {
            if current || !allow_migration {
                return Err(invalid(format!(
                    "foreign server `{}` has no catalog metadata and requires an initial-open migration",
                    row.name
                )));
            }
            legacy.push(row);
            continue;
        };
        if !current {
            return Err(invalid(
                "foreign server metadata exists without its format marker",
            ));
        }
        let envelope: ServerEnvelope = serde_json::from_str(json)?;
        if envelope.format_version != 1 {
            return Err(invalid(format!(
                "unsupported foreign server metadata format {}",
                envelope.format_version
            )));
        }
        insert(&mut definitions, row, envelope.metadata)?;
    }
    validate_foreign_servers(&definitions, roles).map_err(|error| invalid(error.to_string()))?;
    let mut oids = definitions
        .values()
        .map(|s| s.metadata.oid)
        .collect::<BTreeSet<_>>();
    let mut identities = definitions
        .values()
        .map(|s| s.metadata.object_id)
        .collect::<BTreeSet<_>>();
    let mut migrations = Vec::new();
    for row in legacy {
        let oid = loop {
            let candidate = crate::catalog::identity::allocate_catalog_oid("foreign server")
                .map_err(|error| invalid(error.to_string()))?;
            let candidate = u32::try_from(candidate).map_err(|error| invalid(error.to_string()))?;
            if oids.insert(candidate) {
                break candidate;
            }
        };
        let object_id = loop {
            let candidate = crate::catalog::identity::new_nonzero_catalog_identity(
                &row.name,
                "foreign server",
            )?;
            if identities.insert(candidate) {
                break candidate;
            }
        };
        let name = row.name.clone();
        insert(
            &mut definitions,
            row,
            ForeignServerMetadata {
                revision: 0,
                option_order: None,
                wrapper_reference: None,
                oid,
                object_id,
                usage_acl: None,
                owner: RoleIdentity::BOOTSTRAP,
                server_type: None,
                version: None,
            },
        )?;
        migrations.push(catalog_row(&definitions[&name])?);
    }
    validate_foreign_servers(&definitions, roles).map_err(|error| invalid(error.to_string()))?;
    Ok(RestoredServers {
        definitions,
        migrations,
        initialize_format: format != Some(2) && allow_migration,
    })
}

fn insert(
    definitions: &mut uqa_sql::catalog::foreign_server::ForeignServers,
    row: ForeignServerRow,
    metadata: ForeignServerMetadata,
) -> StorageBackendResult<()> {
    let definition = ForeignServerDefinition {
        name: row.name.clone(),
        fdw_type: row.fdw_type,
        options: serde_json::from_str(&row.options_json)?,
        metadata,
    };
    if definitions.contains_key(&row.name) {
        return Err(invalid(format!("duplicate foreign server `{}`", row.name)));
    }
    definitions
        .insert(row.name, definition)
        .map_err(|error| StorageBackendError::backend("foreign servers", error))?;
    Ok(())
}

fn catalog_format(catalog: &dyn CatalogFacade) -> StorageBackendResult<Option<u32>> {
    let Some(marker) = catalog.get_metadata(FORMAT_KEY)? else {
        return Ok(None);
    };
    let marker: serde_json::Value = serde_json::from_str(&marker)?;
    for version in [1, 2] {
        if marker == serde_json::json!({"version": version}) {
            return Ok(Some(version));
        }
    }
    Err(invalid("unsupported foreign server metadata format marker"))
}

fn invalid(message: impl Into<String>) -> StorageBackendError {
    StorageBackendError::Other(message.into())
}

#[cfg(test)]
mod tests;
