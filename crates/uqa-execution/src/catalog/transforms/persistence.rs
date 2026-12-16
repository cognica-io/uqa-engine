//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store one transform per type and language in the caller's catalog transaction.

use uqa_sql::catalog::transforms::{Transform, TransformKey, Transforms};

const PREFIX: &str = "uqa.transform.v1:";

fn metadata_key(key: TransformKey) -> String {
    format!("{PREFIX}{}:{}", key.type_oid, key.language_oid)
}

crate::catalog::text_records::fixed_records!(
    "transform",
    TransformCatalogInput,
    Transforms,
    TransformKey,
    Transform,
    5,
    catalog_oids,
    from_durable_oids
);
