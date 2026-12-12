//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role definitions and membership semantics over explicit catalog values.

use crate::ast::{CreateRoleStmt, RoleAttribute};
use serde::{Deserialize, Serialize};
use uqa_core::memory::OwnedSet;

pub mod capture;
pub mod registry;
pub use registry::{
    CapturedRoleDefinitions, CapturedRoleMemberships, RoleDefinitions, RoleMemberships,
};
pub mod identity;
pub mod password;
pub mod predefined;
pub mod rename;
pub mod session;
pub mod settings;
mod stored;
pub mod tuple;
use identity::RoleBinding;
pub use identity::{RoleIdentity, RoleReference};
mod membership_registry;
pub use membership_registry::{DatabaseRoleView, RoleMembershipCatalog};
pub mod memberships;
pub use memberships::{role_can_set, role_inherits};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleDefinition {
    pub oid: i64,
    /// Durable incarnation independent of the recyclable SQL-visible OID. Zero identifies legacy metadata that requires initial-open migration.
    #[serde(default)]
    pub object_id: [u8; 16],
    /// Version of this definition tuple; even an attribute assignment of the same value creates a new tuple version. Zero requires initial-open conversion.
    #[serde(default)]
    pub revision: u64,
    pub name: String,
    pub attributes: OwnedSet<RoleAttribute>,
    pub connection_limit: i32,
    /// Password verifier stored by `PostgreSQL` role DDL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// `PostgreSQL` timestamp-with-time-zone microseconds, including its two infinity values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RoleMembershipKey {
    pub role: RoleIdentity,
    pub member: RoleIdentity,
    pub grantor: RoleIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleMembership {
    pub oid: i64,
    pub role: RoleBinding,
    pub member: RoleBinding,
    pub grantor: RoleBinding,
    pub admin_option: bool,
    pub inherit_option: bool,
    pub set_option: bool,
}

impl RoleMembership {
    pub fn key(&self) -> RoleMembershipKey {
        RoleMembershipKey {
            role: self.role.identity(),
            member: self.member.identity(),
            grantor: self.grantor.identity(),
        }
    }
}

impl RoleDefinition {
    pub fn identity(&self) -> RoleIdentity {
        RoleIdentity {
            oid: self.oid,
            object_id: self.object_id,
        }
    }

    pub fn bootstrap() -> Self {
        predefined::definition(
            uqa_core::catalog_role::PredefinedRole::BOOTSTRAP,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("fixed bootstrap role")
        .into_uncontrolled()
        .unwrap_or_else(|_| unreachable!("ordinary bootstrap construction"))
    }

    pub fn from_create(statement: &CreateRoleStmt, oid: i64, object_id: [u8; 16]) -> Self {
        Self {
            oid,
            object_id,
            revision: 1,
            name: statement.name.clone(),
            attributes: statement.attributes.iter().copied().collect(),
            connection_limit: statement.connection_limit,
            password: None,
            valid_until: None,
        }
    }

    pub fn has(&self, attribute: RoleAttribute) -> bool {
        self.attributes.contains(&attribute)
    }

    pub fn advance_revision(&mut self) -> Result<(), crate::SQLError> {
        self.revision = self
            .revision
            .checked_add(1)
            .filter(|_| self.revision != 0)
            .ok_or_else(|| {
                crate::SQLError::Internal("invalid or exhausted role tuple revision".into())
            })?;
        Ok(())
    }
}

/// Selected identities used by SQL current-user, session-user and authenticated-role references.
pub trait RoleReferenceNames {
    /// Catalog-only name sources have no executing SQL operation.
    fn security_restricted(&self) -> bool {
        false
    }
    fn current_role(&self) -> RoleReference;
    fn session_role(&self) -> RoleReference;
    /// Session-selected role before any SECURITY DEFINER substitution.
    fn outer_role(&self) -> RoleReference;
    fn authenticated_role(&self) -> RoleReference {
        self.session_role()
    }
}
pub fn resolve_role_specification(
    names: &dyn RoleReferenceNames,
    specification: &crate::ast::RoleSpecification,
) -> RoleReference {
    match specification {
        crate::ast::RoleSpecification::Named(name) => name.clone().into(),
        crate::ast::RoleSpecification::CurrentUser => names.current_role(),
        crate::ast::RoleSpecification::SessionUser => names.session_role(),
    }
}

pub fn resolve_acl_role_specification(
    names: &dyn RoleReferenceNames,
    specification: &crate::ast::RoleRecipient,
    roles: &RoleDefinitions,
) -> Result<uqa_core::catalog_acl::ACLGrantee, crate::SQLError> {
    use crate::ast::RoleRecipient;
    use uqa_core::catalog_acl::ACLGrantee;
    match specification {
        RoleRecipient::Public => Ok(ACLGrantee::Public),
        RoleRecipient::Role(role) => resolve_role_specification(names, role)
            .catalog_name(roles)
            .map(ACLGrantee::Role),
    }
}

pub fn require_role_exists(roles: &RoleDefinitions, name: &str) -> Result<(), crate::SQLError> {
    if roles.contains_key(name) {
        return Ok(());
    }
    Err(crate::SQLError::Routine {
        sqlstate: "42704".into(),
        message: format!("role \"{name}\" does not exist"),
    })
}
pub fn require_set_role(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    current: &(impl identity::RoleSubject + ?Sized),
    target: &str,
) -> Result<(), crate::SQLError> {
    if role_can_set(roles, memberships, current, target) {
        return Ok(());
    }
    Err(crate::SQLError::Routine {
        sqlstate: "42501".into(),
        message: format!("must be able to SET ROLE \"{target}\""),
    })
}

pub mod definition;
pub mod dependencies;
pub mod guards;
pub mod inquiry;
pub mod restoration;
