//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One bounded `pg_cast` record per pair of type OIDs in the caller's catalog transaction.

use uqa_sql::catalog::casts::{CastKey, Casts, StoredCast};

const PREFIX: &str = "uqa.cast.v1:";

fn metadata_key(key: CastKey) -> String {
    format!("{PREFIX}{}:{}", key.source, key.target)
}

crate::catalog::text_records::fixed_records!(
    "cast",
    CastCatalogInput,
    Casts,
    CastKey,
    StoredCast,
    StoredCast::WIDTH,
    fields,
    from_fields
);
