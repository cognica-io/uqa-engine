//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role, membership, and login catalog projections.

use uqa_core::Value;
use uqa_sql::ast::RoleAttribute;
use uqa_sql::catalog::roles::{
    settings::{RoleSettingKey, RoleSettingValues},
    RoleDefinition,
};
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::CatalogReadView;

use super::super::helpers::rows::{bool_value, catalog_array, int_value, row, str_value};

pub fn build_pg_authid(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .roles()
        .map(|role| authid_row(role, false))
        .collect()
}

fn password_column(role: &RoleDefinition, mask_password: bool) -> Value {
    if mask_password {
        str_value("********")
    } else {
        role.password.as_deref().map_or(Value::Null, str_value)
    }
}

fn expiration_column(role: &RoleDefinition) -> Value {
    role.valid_until.map_or(Value::Null, |postgres_micros| {
        Value::Temporal(uqa_core::TemporalValue::TimestampTz { postgres_micros })
    })
}

fn authid_row(role: &RoleDefinition, mask_password: bool) -> ResultRow {
    row([
        ("oid", int_value(role.oid)),
        ("rolname", str_value(role.name.clone())),
        ("rolsuper", bool_value(role.has(RoleAttribute::Superuser))),
        ("rolinherit", bool_value(role.has(RoleAttribute::Inherit))),
        (
            "rolcreaterole",
            bool_value(role.has(RoleAttribute::CreateRole)),
        ),
        (
            "rolcreatedb",
            bool_value(role.has(RoleAttribute::CreateDatabase)),
        ),
        ("rolcanlogin", bool_value(role.has(RoleAttribute::Login))),
        (
            "rolreplication",
            bool_value(role.has(RoleAttribute::Replication)),
        ),
        ("rolconnlimit", int_value(i64::from(role.connection_limit))),
        ("rolpassword", password_column(role, mask_password)),
        ("rolvaliduntil", expiration_column(role)),
        (
            "rolbypassrls",
            bool_value(role.has(RoleAttribute::BypassRLS)),
        ),
    ])
}

fn settings_array(settings: &RoleSettingValues) -> Result<Value, SQLError> {
    catalog_array(
        settings
            .0
            .iter()
            .map(|(name, value)| str_value(format!("{name}={value}")))
            .collect(),
        "pg_db_role_setting.setconfig",
    )
}

fn role_config(catalog: &CatalogReadView, role: &RoleDefinition) -> Result<Value, SQLError> {
    let key = RoleSettingKey {
        database: 0,
        role: Some(role.identity()),
    };
    catalog
        .snapshot()
        .definitions
        .role_settings
        .get(&key)
        .map_or(Ok(Value::Null), settings_array)
}

pub fn build_pg_db_role_setting(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .role_settings
        .iter()
        .map(|(key, settings)| {
            Ok(row([
                ("setdatabase", int_value(i64::from(key.database))),
                ("setrole", int_value(key.role.map_or(0, |role| role.oid))),
                ("setconfig", settings_array(settings)?),
            ]))
        })
        .collect()
}

pub fn build_pg_roles(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .roles()
        .map(|role| {
            let mut result = authid_row(role, true);
            result.insert("rolconfig".into(), role_config(catalog, role)?);
            Ok(result)
        })
        .collect()
}

pub fn build_pg_auth_members(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .role_memberships()
        .map(|membership| {
            Ok(row([
                ("oid", int_value(membership.oid)),
                ("roleid", int_value(i64::from(membership.role.oid))),
                ("member", int_value(i64::from(membership.member.oid))),
                ("grantor", int_value(i64::from(membership.grantor.oid))),
                ("admin_option", bool_value(membership.admin_option)),
                ("inherit_option", bool_value(membership.inherit_option)),
                ("set_option", bool_value(membership.set_option)),
            ]))
        })
        .collect()
}

pub fn build_pg_user(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    build_login_roles(catalog, true)
}

pub fn build_pg_shadow(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    build_login_roles(catalog, false)
}

pub fn build_pg_group(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let memberships: Vec<_> = catalog.role_memberships().collect();
    catalog
        .roles()
        .filter(|role| !role.has(RoleAttribute::Login))
        .map(|role| {
            let members = memberships
                .iter()
                .filter(|membership| i64::from(membership.role.oid) == role.oid)
                .map(|membership| int_value(i64::from(membership.member.oid)))
                .collect();
            Ok(row([
                ("groname", str_value(role.name.clone())),
                ("grosysid", int_value(role.oid)),
                ("grolist", catalog_array(members, "pg_group.grolist")?),
            ]))
        })
        .collect()
}

fn build_login_roles(
    catalog: &CatalogReadView,
    mask_password: bool,
) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .roles()
        .filter(|role| role.has(RoleAttribute::Login))
        .map(|role| {
            Ok(row([
                ("usename", str_value(role.name.clone())),
                ("usesysid", int_value(role.oid)),
                (
                    "usecreatedb",
                    bool_value(role.has(RoleAttribute::CreateDatabase)),
                ),
                ("usesuper", bool_value(role.has(RoleAttribute::Superuser))),
                ("userepl", bool_value(role.has(RoleAttribute::Replication))),
                (
                    "usebypassrls",
                    bool_value(role.has(RoleAttribute::BypassRLS)),
                ),
                ("passwd", password_column(role, mask_password)),
                ("valuntil", expiration_column(role)),
                ("useconfig", role_config(catalog, role)?),
            ]))
        })
        .collect()
}

#[cfg(test)]
mod tests;
