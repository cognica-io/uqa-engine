//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The retained image and incremental catalog records use one fixed representation.

use uqa_sql::catalog::index::operator_families::declared::{IndexSupport, StoredIndexSupport};

const PREFIX: &str = "uqa.index_support.v1:";

fn metadata_key(oid: u32) -> String {
    format!("{PREFIX}{oid}")
}

crate::catalog::text_records::fixed_records!(
    "index support",
    IndexSupportCatalogInput,
    IndexSupport,
    u32,
    StoredIndexSupport,
    StoredIndexSupport::WIDTH,
    fields,
    from_fields
);
