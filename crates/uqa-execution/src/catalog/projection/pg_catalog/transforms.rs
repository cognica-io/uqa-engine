//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expose the registered type, language and optional support routines at the statement snapshot.

use super::super::helpers::rows::{int_value, row};
use crate::catalog::CatalogReadView;
use uqa_sql::ResultRow;

pub(in crate::catalog::projection) fn rows(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .transforms
        .iter()
        .map(|(&key, transform)| {
            let [oid, ty, language, from, to] = transform.catalog_oids(key).map(i64::from);
            row([
                ("oid", int_value(oid)),
                ("trftype", int_value(ty)),
                ("trflang", int_value(language)),
                ("trffromsql", int_value(from)),
                ("trftosql", int_value(to)),
            ])
        })
        .collect()
}
