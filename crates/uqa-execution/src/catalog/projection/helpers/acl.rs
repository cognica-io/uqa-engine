//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` ACL text rendering helpers.

use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::security::default_acl::DefaultRights;
pub fn acl_identifier(name: &str) -> String {
    if name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn acl_role(roles: &RoleDefinitions, role: uqa_core::catalog_role::RoleIdentity) -> String {
    uqa_sql::catalog::roles::inquiry::lookup_role_name_by_oid(roles, role.oid)
        .map_or_else(|| role.oid.to_string(), acl_identifier)
}

pub fn bound_acl_array<P: Into<DefaultRights> + Copy>(
    roles: &RoleDefinitions,
    acl: &[uqa_core::catalog_role::BoundACLEntry<P>],
    label: &str,
) -> Result<uqa_core::Value, uqa_sql::SQLError> {
    let items = acl
        .iter()
        .map(|entry| {
            let grantee = entry
                .role
                .map(|role| acl_role(roles, role))
                .unwrap_or_default();
            let grantor = acl_role(roles, entry.grantor);
            let letters = entry.privileges.into().letters(entry.grant_options.into());
            uqa_core::Value::Str(format!("{grantee}={letters}/{grantor}"))
        })
        .collect();
    super::rows::catalog_array(items, label)
}

/// `aclitem` text of an ACL with one grantable privilege, such as a routine's `X` or a type's `U`: `grantee=P[*]/grantor`, with PUBLIC as an empty grantee.
pub fn object_acl_array(
    roles: &RoleDefinitions,
    acl: &[uqa_sql::ast::ObjectACLEntry],
    privilege: uqa_sql::catalog::security::rights::Privilege,
    label: &str,
) -> Result<uqa_core::Value, uqa_sql::SQLError> {
    let letter = privilege.letter();
    let items = acl
        .iter()
        .map(|entry| {
            let grantee = entry
                .role
                .map(|role| acl_role(roles, role))
                .unwrap_or_default();
            let grantor = acl_role(roles, entry.grantor);
            let grant_option = if entry.grant_option { "*" } else { "" };
            uqa_core::Value::Str(format!("{grantee}={letter}{grant_option}/{grantor}"))
        })
        .collect();
    super::rows::catalog_array(items, label)
}
