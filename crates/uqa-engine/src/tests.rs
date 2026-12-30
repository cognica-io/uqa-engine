//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::{DocumentMetadata, StoredDocument};

#[path = "../tests/support/native_catalog.rs"]
pub(crate) mod native_storage;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[path = "../tests/support/notification_registry.rs"]
pub(crate) mod notification_registry;

#[path = "../tests/support/pg18_oracle.rs"]
pub(crate) mod pg18_oracle;
#[path = "../tests/support/waits.rs"]
pub(crate) mod waits;

fn doc<const N: usize>(pairs: [(&str, Value); N]) -> Document {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn s(v: &str) -> Value {
    Value::Str(v.to_string())
}

fn vector(values: &[f64]) -> Value {
    Value::List(values.iter().copied().map(Value::Float).collect())
}

fn vector_index_kind(engine: &Engine, table: &str, field: &str) -> String {
    let table = engine.table(table).unwrap().expect("table");
    let indexes = table.vector_indexes.read();
    indexes
        .get(field)
        .expect("vector index")
        .index_kind()
        .into()
}

mod api_validation;

mod storage_cancellation;
mod storage_consistency;

mod search_and_vectors;

mod bulk_constraint;
mod catalog;
mod index_columns;
pub(crate) use index_columns::held_fields;
mod index_only;
mod parameters;
mod prepared;
pub(crate) mod prepared_transactions;
pub(crate) mod providers;
mod queries;
mod replication_slots;
pub(crate) mod subscription_relations;
mod system_catalog_locks;
mod system_catalog_security;
mod table_locks;
mod virtual_catalog_names;
pub(crate) mod wal_activity;
mod xml;

mod direct_drop_locks;
mod drop_locks;
mod relation_lock_support;
mod view_locks;
