//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::catalog::{
    projection::helpers::{acl::bound_acl_array, rows::row},
    CatalogReadView,
};
use uqa_core::Value;
use uqa_sql::{ResultRow, SQLError};

pub fn metadata(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    definitions
        .large_objects
        .iter()
        .map(|(&oid, object)| {
            let acl = match &object.acl {
                Some(entries) => bound_acl_array(&definitions.roles, entries, "large object ACL")?,
                None => Value::Null,
            };
            Ok(row([
                ("oid", Value::Int(i64::from(oid))),
                ("lomowner", Value::Int(object.owner.oid)),
                ("lomacl", acl),
            ]))
        })
        .collect()
}
