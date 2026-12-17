//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The operator OID is stable when a declaration completes a shell.

use uqa_sql::catalog::operators::declared::{Operators, StoredOperator};

const PREFIX: &str = "uqa.operator.v1:";

fn metadata_key(oid: u32) -> String {
    format!("{PREFIX}{oid}")
}

crate::catalog::text_records::fixed_records!(
    "operator",
    OperatorCatalogInput,
    Operators,
    u32,
    StoredOperator,
    StoredOperator::WIDTH,
    fields,
    from_fields
);
