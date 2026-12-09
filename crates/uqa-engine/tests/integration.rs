//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

// The required single libtest harness has more than 2,048 generated test descriptors.
#![allow(clippy::large_stack_arrays)]

//! Single integration-test executable for every engine test domain.

use uqa_engine::{sql, Engine};

#[path = "support/legacy_vectors.rs"]
mod legacy_vectors;
#[path = "support/native_storage.rs"]
mod native_storage;
#[path = "support/notification_registry.rs"]
mod notification_registry;
#[path = "support/pg18_oracle.rs"]
mod pg18_oracle;
#[path = "support/pg18_peer.rs"]
mod pg18_peer;
#[path = "support/waits.rs"]
mod waits;
#[path = "support/workspace.rs"]
mod workspace;

#[path = "catalog.rs"]
mod catalog;
#[path = "functions.rs"]
mod functions;
#[path = "graph.rs"]
mod graph;
#[path = "queries.rs"]
mod queries;
#[path = "search.rs"]
mod search;
#[path = "sql_tpch.rs"]
mod sql_tpch;
#[path = "storage.rs"]
mod storage;

fn open_test_provider(provider: usize, path: &std::path::Path) -> Engine {
    match provider {
        0 => Engine::new(),
        1 => Engine::open(path).unwrap(),
        2 | 3 => {
            Engine::from_persistent_provider(persistent_test_provider(provider, path)).unwrap()
        }
        _ => unreachable!(),
    }
}

fn persistent_test_provider(
    provider: usize,
    path: &std::path::Path,
) -> std::sync::Arc<dyn uqa_storage::PersistentStorageProvider> {
    use std::sync::Arc;
    match provider {
        1 => Arc::new(uqa_storage_sqlite::SQLiteStorageProvider::new(
            uqa_storage_sqlite::ManagedConnection::open(path).unwrap(),
        )),
        2 => Arc::new(uqa_storage_sqlite::SQLiteKeyValueStorage::open(path).unwrap()),
        3 => Arc::new(uqa_storage_redb::RedbStorage::open(path).unwrap()),
        _ => unreachable!(),
    }
}
