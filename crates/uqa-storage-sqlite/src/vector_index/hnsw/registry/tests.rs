//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn unrelated_table_writes_do_not_prepare_graph_identity_candidates() {
    use uqa_storage::VectorIndex;
    let connection = crate::ManagedConnection::open_in_memory().unwrap();
    crate::Catalog::open(connection.clone()).unwrap();
    connection
        .bind_native_records(uqa_storage::mvcc::VersionedSessionOptions::default())
        .unwrap();
    let mut index = super::super::SQLiteHNSWIndex::new(connection.clone(), "docs", "embedding", 2);
    index.add(1, vec![1.0, 0.0]).unwrap();
    index.initialize().unwrap();
    connection.begin_transaction().unwrap();
    let mut unrelated = crate::SQLiteVectorIndex::new(connection.clone(), "other", "embedding", 2);
    unrelated.add(1, vec![0.0, 1.0]).unwrap();
    let snapshot = Arc::try_unwrap(connection.native_snapshot().unwrap().unwrap())
        .ok()
        .unwrap();
    assert!(connection
        .hnsw_graphs()
        .prepare_commit(&connection.hnsw_cache_affinity(), || Ok(snapshot))
        .unwrap()
        .is_none());
    connection.rollback_transaction().unwrap();
}

#[test]
fn graph_registry_bounds_weak_entries_and_retires_dead_slot_names() {
    let registry = HNSWGraphRegistry::default();
    let affinity = StorageSessionAffinity::new();
    let handles: Vec<_> = (0..MAX_SLOTS)
        .map(|id| {
            registry.slot(
                &affinity,
                "docs",
                &format!("field_{id}"),
                2,
                HNSWIndexParams::default(),
            )
        })
        .collect();
    assert_eq!(registry.slots.lock().len(), MAX_SLOTS);
    let overflow = registry.slot(&affinity, "docs", "overflow", 2, HNSWIndexParams::default());
    assert_eq!(registry.slots.lock().len(), MAX_SLOTS);
    let same = registry.slot(&affinity, "docs", "field_0", 2, HNSWIndexParams::default());
    assert!(Arc::ptr_eq(&same, &handles[0]));
    drop((handles, same));
    let replacement = registry.slot(
        &affinity,
        "docs",
        "replacement",
        2,
        HNSWIndexParams::default(),
    );
    assert_eq!(registry.slots.lock().len(), 2);
    drop((overflow, replacement));
    assert!(registry
        .slots
        .lock()
        .iter()
        .all(|slot| slot.upgrade().is_none()));
}
#[test]
fn inactive_graph_slots_do_not_request_native_snapshots() {
    let registry = HNSWGraphRegistry::default();
    let affinity = StorageSessionAffinity::new();
    assert!(registry
        .prepare_commit(&affinity, || panic!("empty registry must not capture"))
        .unwrap()
        .is_none());
    let slot = registry.slot(
        &affinity,
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    assert!(registry
        .prepare_commit(&affinity, || panic!("empty graph must not capture"))
        .unwrap()
        .is_none());
    drop(slot);
    assert!(registry
        .prepare_commit(&affinity, || panic!("dead slot must not capture"))
        .unwrap()
        .is_none());
}

#[test]
fn native_snapshot_capture_does_not_hold_registry_membership_locks() {
    use uqa_storage::VectorIndex;
    let connection = crate::ManagedConnection::open_in_memory().unwrap();
    crate::Catalog::open(connection.clone()).unwrap();
    connection
        .bind_native_records(uqa_storage::mvcc::VersionedSessionOptions::default())
        .unwrap();
    let mut index = super::super::SQLiteHNSWIndex::new(connection.clone(), "docs", "embedding", 2);
    index.add(1, vec![1.0, 0.0]).unwrap();
    index.initialize().unwrap();
    let registry = connection.hnsw_graphs();
    let affinity = connection.hnsw_cache_affinity();
    let result = registry.prepare_commit(&affinity, || {
        assert!(
            registry.slots.try_lock().is_some(),
            "snapshot I/O must not serialize registry membership"
        );
        assert!(
            index.graph.local.try_write().is_some(),
            "snapshot I/O must not hold a graph slot lock"
        );
        Err(crate::SQLiteError::StorageBackend("capture stopped".into()))
    });
    assert!(
        matches!(result, Err(crate::SQLiteError::StorageBackend(message)) if message == "capture stopped")
    );
    let snapshot = Arc::try_unwrap(connection.native_snapshot().unwrap().unwrap())
        .ok()
        .unwrap();
    assert!(snapshot.view.private_revision().is_none());
    assert!(registry
        .prepare_commit(&affinity, || Ok(snapshot))
        .unwrap()
        .is_none());
}
