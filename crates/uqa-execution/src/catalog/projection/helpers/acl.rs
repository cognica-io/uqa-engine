//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` ACL text rendering helpers.

use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::security::default_acl::DefaultRights;
pub fn acl_identifier(name: &str) -> String {
    if name.bytes().enumerate().all(|(index, byte)| {
        byte == b'_' || byte.is_ascii_lowercase() || index > 0 && byte.is_ascii_digit()
    }) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

pub fn bound_acl_array<P: Into<DefaultRights> + Copy>(
    roles: &RoleDefinitions,
    acl: &[uqa_core::catalog_role::BoundAclEntry<P>],
    label: &str,
) -> Result<uqa_core::Value, uqa_sql::SQLError> {
    use uqa_sql::catalog::roles::identity::RoleSubject;
    let name = |role: uqa_core::catalog_role::RoleIdentity| {
        role.role_name(roles).map(acl_identifier).ok_or_else(|| {
            uqa_sql::SQLError::Internal(format!("{label} references a missing role"))
        })
    };
    let items = acl
        .iter()
        .map(|entry| {
            let grantee = entry.role.map(name).transpose()?.unwrap_or_default();
            let grantor = name(entry.grantor)?;
            let letters = entry.privileges.into().letters(entry.grant_options.into());
            Ok(uqa_core::Value::Str(format!(
                "{grantee}={letters}/{grantor}"
            )))
        })
        .collect::<Result<Vec<_>, uqa_sql::SQLError>>()?;
    super::rows::catalog_array(items, label)
}

/// `aclitem` text of an ACL with one grantable privilege, such as a routine's `X` or a type's `U`: `grantee=P[*]/grantor`, with PUBLIC as an empty grantee.
pub fn object_acl_items(
    roles: &RoleDefinitions,
    acl: &[uqa_sql::ast::ObjectAclEntry],
    privilege: char,
    object_kind: &str,
) -> Result<Vec<uqa_core::Value>, uqa_sql::SQLError> {
    use uqa_sql::catalog::roles::identity::RoleSubject;
    let name = |identity: uqa_core::catalog_role::RoleIdentity| {
        identity
            .role_name(roles)
            .map(acl_identifier)
            .ok_or_else(|| {
                uqa_sql::SQLError::Internal(format!(
                    "{object_kind} ACL references a missing role incarnation"
                ))
            })
    };
    acl.iter()
        .map(|entry| {
            let grantee = entry.role.map(name).transpose()?.unwrap_or_default();
            let grantor = name(entry.grantor)?;
            Ok(uqa_core::Value::Str(format!(
                "{grantee}={privilege}{}/{grantor}",
                if entry.grant_option { "*" } else { "" }
            )))
        })
        .collect()
}
