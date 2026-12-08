//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database ownership and ACL references retain role incarnations independently of names.

use super::super::role_bindings;
use super::{DatabaseACLEntry, DatabasePrivileges, DatabaseSecurity};
use crate::catalog::roles::{RoleDefinitions, RoleIdentity};
use serde::{Deserialize, Serialize};
use uqa_core::catalog_acl::ACLGrantee;

mod validation;

pub type BoundDatabaseACLEntry = uqa_core::catalog_role::BoundACLEntry<DatabasePrivileges>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundDatabaseSecurity {
    pub role_owner: RoleIdentity,
    pub acl: Option<Vec<BoundDatabaseACLEntry>>,
}

fn role_name(roles: &RoleDefinitions, identity: RoleIdentity) -> Result<&str, String> {
    role_bindings::role_name(roles, identity, "database")
}

impl BoundDatabaseSecurity {
    pub const INITIAL_OWNER: RoleIdentity = RoleIdentity::BOOTSTRAP;

    /// Bootstrap templates grant PUBLIC the connect privilege and the original owner all database privileges.
    pub fn template() -> Self {
        let owner = RoleIdentity::BOOTSTRAP;
        let grant = |role, privileges| BoundDatabaseACLEntry {
            role,
            grantor: owner,
            privileges,
            grant_options: DatabasePrivileges::default(),
        };
        Self {
            role_owner: owner,
            acl: Some(vec![
                grant(
                    None,
                    DatabasePrivileges {
                        connect: true,
                        ..DatabasePrivileges::default()
                    },
                ),
                grant(Some(owner), DatabasePrivileges::ALL),
            ]),
        }
    }

    pub fn bootstrap() -> Self {
        Self {
            role_owner: Self::INITIAL_OWNER,
            acl: None,
        }
    }

    pub fn depends_on(&self, role: RoleIdentity) -> bool {
        self.role_owner == role
            || self.acl.as_ref().is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.role == Some(role) || entry.grantor == role)
            })
    }

    pub fn bind(security: &DatabaseSecurity, roles: &RoleDefinitions) -> Result<Self, String> {
        super::validate_stored_database_security(security, roles)?;
        let bind = |name: &str| role_bindings::bind_role(roles, name, "database");
        Ok(Self {
            role_owner: bind(&security.role_owner)?,
            acl: security
                .acl
                .as_ref()
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            Ok(BoundDatabaseACLEntry {
                                role: entry.role.role_name().map(bind).transpose()?,
                                grantor: bind(
                                    entry.grantor.as_deref().unwrap_or(&security.role_owner),
                                )?,
                                privileges: entry.privileges,
                                grant_options: entry.grant_options,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .transpose()?,
        })
    }

    /// Project current names without rewriting or rebinding the stored references.
    pub fn resolve(&self, roles: &RoleDefinitions) -> Result<DatabaseSecurity, String> {
        let name = |identity| role_name(roles, identity).map(str::to_owned);
        Ok(DatabaseSecurity {
            role_owner: name(self.role_owner)?,
            acl: self
                .acl
                .as_ref()
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            Ok(DatabaseACLEntry {
                                role: entry
                                    .role
                                    .map(name)
                                    .transpose()?
                                    .map_or(ACLGrantee::Public, ACLGrantee::Role),
                                grantor: Some(name(entry.grantor)?),
                                privileges: entry.privileges,
                                grant_options: entry.grant_options,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests;
