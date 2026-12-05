//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One ACL entry of an object with a single grantable privilege, such as a routine's `EXECUTE` or a type's `USAGE`.

use serde::{Deserialize, Serialize};

/// One explicit ACL entry. Each object kind supplies its `PostgreSQL` default when the ACL is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "ObjectAclEntry")]
pub struct ObjectACLEntry {
    /// An explicit null means PUBLIC; a missing grantee is invalid.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub role: Option<uqa_core::catalog_role::RoleIdentity>,
    pub grantor: uqa_core::catalog_role::RoleIdentity,
    pub grant_option: bool,
}
