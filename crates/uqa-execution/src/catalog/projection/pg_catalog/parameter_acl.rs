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
    defs.parameter_grants
        .iter()
        .map(|(name, value)| {
            Ok(row([
                ("oid", Value::Int(i64::from(value.oid))),
                ("parname", str_value(name.as_str())),
                (
                    "paracl",
                    bound_acl_array(&defs.roles, &value.acl, "parameter ACL")?,
                ),
            ]))
        })
        .collect()
}
