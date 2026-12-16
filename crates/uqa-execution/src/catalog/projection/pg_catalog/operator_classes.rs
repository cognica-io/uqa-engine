//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator classes, their families and their access methods from the SQL catalog.

use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use uqa_sql::catalog::access_methods::{AccessMethodKind, ACCESS_METHODS};
use uqa_sql::ResultRow;

pub(in crate::catalog::projection) fn access_methods() -> Vec<ResultRow> {
    ACCESS_METHODS
        .iter()
        .map(|method| {
            row([
                ("oid", int_value(i64::from(method.oid.0))),
                ("amname", str_value(method.name)),
                ("amhandler", int_value(i64::from(method.handler_oid.0))),
                (
                    "amtype",
                    str_value(match method.kind {
                        AccessMethodKind::Table => "t",
                        AccessMethodKind::Index => "i",
                    }),
                ),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn families(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .index_support
        .families()
        .map(|family| {
            row([
                ("oid", int_value(i64::from(family.oid))),
                ("opfmethod", int_value(i64::from(family.method))),
                ("opfname", str_value(family.name)),
                ("opfnamespace", int_value(family.namespace)),
                ("opfowner", int_value(family.owner.oid)),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn rows(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .index_support
        .classes()
        .map(|class| {
            row([
                ("oid", int_value(i64::from(class.identity.oid))),
                ("opcmethod", int_value(i64::from(class.identity.method))),
                ("opcname", str_value(class.identity.name)),
                ("opcnamespace", int_value(class.identity.namespace)),
                ("opcowner", int_value(class.identity.owner.oid)),
                ("opcfamily", int_value(i64::from(class.family))),
                ("opcintype", int_value(i64::from(class.input))),
                ("opcdefault", bool_value(class.default)),
                ("opckeytype", int_value(i64::from(class.key))),
            ])
        })
        .collect()
}
