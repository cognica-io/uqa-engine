//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Authorization values and ACL operations for catalog execution.

pub mod columns;
pub mod schema;
pub mod sequence;
pub mod table;

pub use uqa_sql::catalog::security::database::{
    BoundDatabaseSecurity, DatabaseAclEntry, DatabasePrivileges, DatabaseSecurity,
};

pub use uqa_sql::catalog::security::{BoundSequenceSecurity, SequenceSecurity};

pub use uqa_sql::catalog::security::{BoundTableSecurity, TableSecurity};

pub use uqa_sql::catalog::security::{BoundSchemaSecurity, SchemaSecurity};

pub mod role_lifecycle;
pub mod role_settings;
pub mod roles;

pub mod database_lifecycle;
pub mod default_acl;
pub mod parameters;

pub mod builtin_routines;
pub mod routine_inquiry;
pub mod sequence_inquiry;
pub mod sequence_lifecycle;
pub mod type_inquiry;

pub mod table_inquiry;

pub mod system_relations;
pub mod table_grants;

pub mod foreign_authorization;
pub mod table_authorization;
pub mod table_maintenance;

pub mod table_ownership;

pub mod relation_authority;
pub mod relation_ownership;
pub mod relation_restoration;

/// Role dependencies created by the grantee and grantor of each explicit ACL entry.
pub(crate) fn referenced_acl_roles<P>(
    owner: uqa_core::catalog_role::RoleIdentity,
    entries: Option<&[uqa_core::catalog_role::BoundAclEntry<P>]>,
) -> std::collections::BTreeSet<uqa_core::catalog_role::RoleIdentity> {
    entries
        .into_iter()
        .flatten()
        .flat_map(|entry| entry.role.into_iter().chain(std::iter::once(entry.grantor)))
        .filter(|role| *role != owner)
        .collect()
}
