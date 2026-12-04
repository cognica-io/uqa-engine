//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::catalog::{
    projection::helpers::{
        acl::bound_acl_array,
        rows::{row, str_value},
    },
    CatalogReadView,
};
use uqa_core::Value;
use uqa_sql::{ResultRow, SQLError};

pub fn rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let defs = &catalog.snapshot().definitions;
    defs.default_acls
        .iter()
        .map(|(key, value)| {
            Ok(row([
                ("oid", Value::Int(i64::from(value.oid))),
                ("defaclrole", Value::Int(key.owner.oid)),
                ("defaclnamespace", Value::Int(i64::from(key.namespace))),
                ("defaclobjtype", str_value(key.object.code())),
                (
                    "defaclacl",
                    bound_acl_array(&defs.roles, &value.acl, "default ACL")?,
                ),
            ]))
        })
        .collect()
}
