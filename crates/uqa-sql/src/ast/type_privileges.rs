//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! GRANT and REVOKE for objects whose grantable privilege is USAGE.

use serde::{Deserialize, Serialize};

use super::{AclRoleSpecification, RoleSpecification, TypeObjectKind};

/// A privilege named by `GRANT | REVOKE ... ON TYPE | DOMAIN`. Types have only `USAGE`; other names are rejected after the targets are resolved, as `PostgreSQL` does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypePrivilege {
    Usage,
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeRevokeBehavior {
    Restrict,
    Cascade,
}

/// GRANT or REVOKE on a type, domain, foreign server or foreign data wrapper. The original struct name is part of the diagnostic for malformed stored type grants.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantTypeStmt<K = TypeObjectKind> {
    pub kind: K,
    pub is_grant: bool,
    pub grant_option: bool,
    pub grant_option_only: bool,
    pub privileges: Vec<TypePrivilege>,
    /// Object names as written, qualified for kinds that support schema qualification.
    pub names: Vec<String>,
    pub grantees: Vec<AclRoleSpecification>,
    pub grantor: Option<RoleSpecification>,
    pub revoke_behavior: TypeRevokeBehavior,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForeignUsageTarget {
    Server,
    DataWrapper,
}

pub type GrantForeignUsageStmt = GrantTypeStmt<ForeignUsageTarget>;
