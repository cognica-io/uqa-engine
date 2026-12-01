//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-server catalog identity and ownership, independent of a transport implementation.

use super::roles::{identity::RoleSubject, RoleIdentity};
use crate::catalog::roles::RoleDefinitions;
use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uqa_core::memory::OwnedMap;

mod registry;
pub use registry::{CapturedForeignServers, ForeignServers};

/// A foreign server OID bound to the incarnation that owns dependent objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignServerReference {
    pub oid: u32,
    pub object_id: [u8; 16],
}

impl From<&ForeignServerDefinition> for ForeignServerReference {
    fn from(server: &ForeignServerDefinition) -> Self {
        Self {
            oid: server.metadata.oid,
            object_id: server.metadata.object_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignServerMetadata {
    pub oid: u32,
    pub object_id: [u8; 16],
    /// Catalog tuple revision. A definition created before ALTER support has its initial revision.
    #[serde(default, skip_serializing_if = "initial_revision")]
    pub revision: u64,
    pub owner: RoleIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_acl: Option<Vec<crate::ast::ObjectAclEntry>>,
    pub server_type: Option<String>,
    pub version: Option<String>,
    /// Written option names, absent only in preceding map-only records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_order: Option<Vec<String>>,
    /// Missing only while restoring a catalog that predates wrapper identities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_reference: Option<super::foreign_wrapper::ForeignWrapperReference>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde passes the field by reference.
const fn initial_revision(revision: &u64) -> bool {
    *revision == 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignServerDefinition {
    pub name: String,
    pub fdw_type: String,
    pub options: OwnedMap<String, String>,
    pub metadata: ForeignServerMetadata,
}

impl ForeignServerMetadata {
    pub fn advance_revision(&mut self) -> Result<(), SQLError> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("foreign server tuple revision exhausted".into()))?;
        Ok(())
    }
}

impl ForeignServerDefinition {
    pub fn bound_wrapper<'a>(
        &self,
        wrappers: &'a super::foreign_wrapper::ForeignWrappers,
    ) -> Result<&'a super::foreign_wrapper::ForeignWrapperDefinition, SQLError> {
        let reference = self.metadata.wrapper_reference.ok_or_else(|| {
            SQLError::Internal(format!(
                "foreign server `{}` has no wrapper identity",
                self.name
            ))
        })?;
        super::foreign_wrapper::bound_wrapper(wrappers, &self.fdw_type, reference)
    }
}

/// Validate identities before publishing any restored definition. A name, OID or incarnation cannot alias another server, and an owner must still be the role incarnation that created it.
pub fn validate_foreign_servers(
    servers: &impl super::named_definitions::NamedDefinitionView<ForeignServerDefinition>,
    roles: &RoleDefinitions,
) -> Result<(), SQLError> {
    let mut oids = BTreeSet::new();
    let mut identities = BTreeSet::new();
    for (name, server) in servers.iter() {
        let metadata = &server.metadata;
        validate_foreign_server_name(name)?;
        if name != &server.name {
            return Err(invalid(name, "invalid catalog name"));
        }
        if metadata.oid < super::oids::FIRST_NORMAL_OBJECT_ID || !oids.insert(metadata.oid) {
            return Err(invalid(name, "invalid or duplicate catalog OID"));
        }
        if metadata.object_id == [0; 16] || !identities.insert(metadata.object_id) {
            return Err(invalid(name, "invalid or duplicate object identity"));
        }
        if let Some(order) = &metadata.option_order {
            let names = order.iter().collect::<BTreeSet<_>>();
            if names.len() != order.len()
                || order.len() != server.options.len()
                || order.iter().any(|name| !server.options.contains_key(name))
            {
                return Err(invalid(name, "option order disagrees with stored options"));
            }
        }
        if !metadata.owner.is_valid() || metadata.owner.role_definition(roles).is_none() {
            return Err(invalid(name, "owner references a missing or replaced role"));
        }
    }
    Ok(())
}

/// SQL rejects an empty identifier during parsing; direct callers must reject it before a durable definition is written.
pub fn validate_foreign_server_name(name: &str) -> Result<(), SQLError> {
    if name.is_empty() {
        return Err(invalid(name, "invalid catalog name"));
    }
    Ok(())
}

fn invalid(name: &str, reason: &str) -> SQLError {
    SQLError::Internal(format!("foreign server `{name}`: {reason}"))
}

#[cfg(test)]
mod tests;
