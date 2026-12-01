//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator classes, their families and their access methods from the SQL catalog.

use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use uqa_sql::catalog::{
    access_methods::{AccessMethodKind, ACCESS_METHODS},
    index::operator_families::OPERATOR_FAMILIES,
};
use uqa_sql::{catalog::index::operator_classes::builtin_operator_classes, ResultRow};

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

pub(in crate::catalog::projection) fn families() -> Vec<ResultRow> {
    OPERATOR_FAMILIES
        .iter()
        .map(|family| {
            row([
                ("oid", int_value(i64::from(family.oid))),
                ("opfmethod", int_value(i64::from(family.method))),
                ("opfname", str_value(family.name)),
                ("opfnamespace", int_value(11)),
                ("opfowner", int_value(10)),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn rows() -> Vec<ResultRow> {
    builtin_operator_classes()
        .map(|class| {
            row([
                ("oid", int_value(i64::from(class.oid))),
                ("opcmethod", int_value(i64::from(class.method))),
                ("opcname", str_value(class.name)),
                ("opcnamespace", int_value(11)),
                ("opcowner", int_value(10)),
                ("opcfamily", int_value(i64::from(class.family))),
                ("opcintype", int_value(i64::from(class.input))),
                ("opcdefault", bool_value(class.default)),
                ("opckeytype", int_value(i64::from(class.key))),
            ])
        })
        .collect()
}
