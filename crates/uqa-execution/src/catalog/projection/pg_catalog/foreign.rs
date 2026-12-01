//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign catalog projections use the retained object references and written option order.

use super::super::helpers::{
    acl::object_acl_items,
    rows::{catalog_array, int_value, row, str_value},
};
use crate::catalog::CatalogReadView;
use uqa_core::Value;
use uqa_sql::{catalog::foreign_wrapper::ForeignWrapperHandler, ResultRow, SQLError};

pub fn wrappers(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    definitions
        .foreign_wrappers
        .values()
        .map(|wrapper| {
            let handler = match &wrapper.handler {
                ForeignWrapperHandler::None => 0,
                ForeignWrapperHandler::Function(function) => i64::from(function.oid),
                ForeignWrapperHandler::Native(native) => native.handler_oid(),
            };
            let acl = usage_acl_value(
                catalog,
                wrapper.catalog_usage_acl().as_deref(),
                "foreign-data wrapper",
                "pg_foreign_data_wrapper.fdwacl",
            )?;
            Ok(row([
                ("oid", int_value(i64::from(wrapper.identity.oid))),
                ("fdwname", str_value(&wrapper.name)),
                ("fdwowner", int_value(wrapper.owner.oid)),
                ("fdwhandler", int_value(handler)),
                (
                    "fdwvalidator",
                    int_value(
                        wrapper
                            .validator
                            .as_ref()
                            .map_or(0, |function| i64::from(function.oid)),
                    ),
                ),
                ("fdwacl", acl),
                (
                    "fdwoptions",
                    option_array(
                        wrapper
                            .options
                            .iter()
                            .map(|(name, value)| Ok((name.as_str(), value.as_str()))),
                    )?,
                ),
            ]))
        })
        .collect()
}

pub fn servers(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .foreign_servers
        .values()
        .map(|server| {
            let metadata = &server.metadata;
            let wrapper = metadata.wrapper_reference.ok_or_else(|| {
                SQLError::Internal(format!(
                    "foreign server `{}` has no wrapper identity",
                    server.name
                ))
            })?;
            Ok(row([
                ("oid", int_value(i64::from(metadata.oid))),
                ("srvname", str_value(&server.name)),
                ("srvowner", int_value(metadata.owner.oid)),
                ("srvfdw", int_value(i64::from(wrapper.oid))),
                (
                    "srvtype",
                    metadata
                        .server_type
                        .as_deref()
                        .map_or(Value::Null, str_value),
                ),
                (
                    "srvversion",
                    metadata.version.as_deref().map_or(Value::Null, str_value),
                ),
                (
                    "srvacl",
                    usage_acl_value(
                        catalog,
                        metadata.usage_acl.as_deref(),
                        "foreign server",
                        "pg_foreign_server.srvacl",
                    )?,
                ),
                (
                    "srvoptions",
                    option_array(uqa_sql::schema::foreign_servers::ordered_option_pairs(
                        &server.options,
                        metadata.option_order.as_deref(),
                    ))?,
                ),
            ]))
        })
        .collect()
}

pub fn tables(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .foreign_tables
        .values()
        .filter(|table| table.server_reference.is_some())
        .map(|table| {
            Ok(row([
                (
                    "ftrelid",
                    int_value(i64::from(table.relation_oids().relation)),
                ),
                ("ftserver", int_value(i64::from(table.server_oid()?))),
                (
                    "ftoptions",
                    option_array(uqa_sql::schema::foreign_servers::ordered_option_pairs(
                        &table.options,
                        Some(&table.option_order),
                    ))?,
                ),
            ]))
        })
        .collect()
}

fn usage_acl_value(
    catalog: &CatalogReadView,
    acl: Option<&[uqa_sql::ast::ObjectAclEntry]>,
    object: &str,
    column: &str,
) -> Result<Value, SQLError> {
    let Some(acl) = acl else {
        return Ok(Value::Null);
    };
    catalog_array(
        object_acl_items(&catalog.snapshot().definitions.roles, acl, 'U', object)?,
        column,
    )
}

pub fn user_mappings(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .user_mappings
        .iter()
        .map(|(key, mapping)| {
            Ok(row([
                ("oid", int_value(i64::from(mapping.oid))),
                ("umuser", int_value(key.role.map_or(0, |role| role.oid))),
                ("umserver", int_value(i64::from(key.server.oid))),
                ("umoptions", mapping_options(mapping)?),
            ]))
        })
        .collect()
}

pub fn visible_user_mappings(
    catalog: &CatalogReadView,
    current: &uqa_sql::catalog::roles::RoleReference,
) -> Result<Vec<ResultRow>, SQLError> {
    use std::collections::BTreeMap;
    use uqa_sql::catalog::foreign_server::ForeignServerReference;
    let definitions = &catalog.snapshot().definitions;
    if definitions.user_mappings.is_empty() {
        return Ok(Vec::new());
    }
    let servers: BTreeMap<_, _> = definitions
        .foreign_servers
        .values()
        .map(|server| (ForeignServerReference::from(server), server))
        .collect();
    let names: BTreeMap<_, _> = definitions
        .roles
        .values()
        .map(|role| (role.identity(), role.name.as_str()))
        .collect();
    definitions
        .user_mappings
        .iter()
        .map(|(key, mapping)| {
            let server = servers.get(&key.server).ok_or_else(|| {
                SQLError::Internal("user mapping references a missing server incarnation".into())
            })?;
            let name = match key.role {
                None => "public",
                Some(role) => names.get(&role).copied().ok_or_else(|| {
                    SQLError::Internal("user mapping references a missing role incarnation".into())
                })?,
            };
            let options = if key.options_visible(
                server,
                current,
                &definitions.roles,
                &definitions.role_memberships,
            ) {
                mapping_options(mapping)?
            } else {
                Value::Null
            };
            Ok(row([
                ("umid", int_value(i64::from(mapping.oid))),
                ("srvid", int_value(i64::from(key.server.oid))),
                ("srvname", str_value(&server.name)),
                ("umuser", int_value(key.role.map_or(0, |role| role.oid))),
                ("usename", str_value(name)),
                ("umoptions", options),
            ]))
        })
        .collect()
}

fn mapping_options(
    mapping: &uqa_sql::catalog::foreign_user_mapping::UserMapping,
) -> Result<Value, SQLError> {
    option_array(
        mapping
            .options
            .iter()
            .map(|(name, value)| Ok((name.as_str(), value.as_str()))),
    )
}

fn option_array<'a>(
    options: impl Iterator<Item = Result<(&'a str, &'a str), SQLError>>,
) -> Result<Value, SQLError> {
    let values: Vec<_> = options
        .map(|pair| pair.map(|(name, value)| Value::Str(format!("{name}={value}"))))
        .collect::<Result<_, _>>()?;
    if values.is_empty() {
        Ok(Value::Null)
    } else {
        catalog_array(values, "foreign catalog options")
    }
}
