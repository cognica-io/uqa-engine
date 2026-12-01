//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Encoding conversion rows from the SQL bootstrap catalog.

use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use uqa_sql::{
    catalog::{
        conversions::DEFAULT_CONVERSIONS,
        oids::{current_user_oid, schema_oid},
    },
    ResultRow,
};

pub(in crate::catalog::projection) fn rows() -> Vec<ResultRow> {
    DEFAULT_CONVERSIONS
        .iter()
        .map(|conversion| {
            row([
                ("oid", int_value(i64::from(conversion.oid))),
                ("conname", str_value(conversion.name)),
                ("connamespace", int_value(schema_oid("pg_catalog"))),
                ("conowner", int_value(current_user_oid())),
                (
                    "conforencoding",
                    int_value(i64::from(conversion.source_encoding)),
                ),
                (
                    "contoencoding",
                    int_value(i64::from(conversion.target_encoding)),
                ),
                ("conproc", int_value(i64::from(conversion.procedure))),
                ("condefault", bool_value(true)),
            ])
        })
        .collect()
}
