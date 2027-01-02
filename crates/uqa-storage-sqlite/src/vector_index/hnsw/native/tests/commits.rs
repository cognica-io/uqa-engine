//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::DocumentStore;

#[test]
fn cold_native_searches_retain_only_the_invoking_sessions_loaded_graph() {
    let (connection, cold) = fixture();
    let reader = SQLiteHNSWIndex::open_existing(
        connection.new_session(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
    assert_eq!(loading::RESTORED_GRAPHS.get(), 1);
    loading::RESTORED_GRAPHS.set(0);
    for _ in 0..3 {
        assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
    }
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
    drop((reader, cold, connection));
}

#[test]
fn committed_graph_aliases_survive_the_promoting_sessions_retirement() {
    let (connection, index) = fixture();
    let original = graph(&index);
    let writer = connection.new_session();
    let mut unrelated = SQLiteVectorIndex::new(writer.clone(), "docs", "other", 2);
    unrelated.add(4, vec![0.0, -1.0]).unwrap();
    drop((unrelated, writer));
    let reader = SQLiteHNSWIndex::open_existing(
        connection.new_session(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
    assert!(std::ptr::eq(
        &raw const *original,
        &raw const *graph(&reader)
    ));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[test]
fn cold_handles_do_not_keep_another_sessions_graph_allowance_alive() {
    let (connection, cold) = fixture();
    let writer = connection.new_session();
    let index = SQLiteHNSWIndex::open_existing(
        writer.clone(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    let control = writer.retention_control().unwrap();
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    assert!(control.memory().used() > 0);
    drop((index, writer));
    let retained = control.memory().used();
    assert!(connection
        .hnsw_graphs()
        .prepare_commit(&connection.hnsw_cache_affinity(), || {
            panic!("expired weak graph payload must not request a native snapshot")
        })
        .unwrap()
        .is_none());
    drop(cold);
    assert_eq!(control.memory().used(), 0);
    assert_eq!(
        retained, 0,
        "an unqueried handle must not retain a retired session's graph allowance"
    );
    drop(connection);
}

#[test]
fn rejected_hnsw_previews_do_not_certify_a_failed_commits_graph() {
    let (connection, mut index) = fixture();
    let old = graph(&index);
    let committed = index.snapshot().unwrap();
    assert_eq!(nearest(&*committed, &[1.0, 0.0]), vec![1]);
    connection.begin_transaction().unwrap();
    let mut unrelated = SQLiteVectorIndex::new(connection.clone(), "docs", "other", 2);
    unrelated.add(4, vec![0.0, -1.0]).unwrap();
    index
        .persistent
        .write_native(|read, batch| {
            use crate::mvcc::native::{NativeRecord, NativeRecordFamily as Family};
            let owner = read.owner.unwrap();
            let metadata = read
                .snapshot
                .read_row(Family::HNSWIndexes, owner, &[read.field()], |row| {
                    Ok(NativeRecord::encode(
                        Family::HNSWIndexes,
                        owner,
                        row,
                        &read.snapshot.control,
                    )?)
                })?
                .unwrap();
            batch.preview_hnsw_record(metadata.key(), Some(metadata.row()))?;
            batch.hnsw_mutation(
                metadata.key(),
                uqa_storage::hnsw_index::HNSWMutation::Replace {
                    document: 1,
                    vectors: &[vec![1.0, 0.0]],
                },
            )?;
            Ok(())
        })
        .unwrap()
        .unwrap();
    let private = graph(&index);
    let revision = index.persisted_revision().unwrap().unwrap();
    assert!(connection
        .commit_transaction()
        .unwrap_err()
        .to_string()
        .contains("vector preview does not match its ordered input journal"));
    connection.rollback_transaction().unwrap();
    assert_eq!(index.persisted_revision().unwrap().unwrap(), revision);
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    assert!(!std::ptr::eq(
        &raw const *private,
        &raw const *graph(&index)
    ));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
    assert!(std::ptr::eq(&raw const *old, &raw const *graph(&index)));
    index.add(3, vec![-1.0, 0.0]).unwrap();
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    assert_eq!(nearest(&index, &[-1.0, 0.0]), vec![3]);
    assert_eq!(old.count().unwrap(), 2);
}

#[test]
fn independent_native_read_views_do_not_evict_each_others_graphs() {
    let (connection, mut index) = fixture();
    let reader_connection = connection.new_session();
    reader_connection.begin_transaction().unwrap();
    let reader = SQLiteHNSWIndex::open_existing(
        reader_connection.clone(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    let old = graph(&reader);
    drop(graph(&index));
    index.add(3, vec![-1.0, 0.0]).unwrap();
    let current = graph(&index);
    loading::RESTORED_GRAPHS.set(0);
    for _ in 0..3 {
        assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
        assert_eq!(nearest(&index, &[-1.0, 0.0]), vec![3]);
    }
    assert_eq!(
        loading::RESTORED_GRAPHS.get(),
        0,
        "stable read views must reuse their own graph generations"
    );
    assert_eq!(old.count().unwrap(), 2);
    assert_eq!(current.count().unwrap(), 3);
    let fresh = SQLiteHNSWIndex::open_existing(
        connection.new_session(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    assert_eq!(nearest(&fresh, &[-1.0, 0.0]), vec![3]);
    assert!(std::ptr::eq(&raw const *current, &raw const *graph(&fresh)));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
    reader_connection.rollback_transaction().unwrap();
}

#[test]
fn retained_native_snapshots_keep_their_graph_across_live_writes() {
    let (_connection, mut index) = fixture();
    drop(graph(&index));
    let retained = index.snapshot().unwrap();
    index.add(3, vec![-1.0, 0.0]).unwrap();
    loading::RESTORED_GRAPHS.set(0);
    for _ in 0..3 {
        assert_eq!(nearest(&*retained, &[1.0, 0.0]), vec![1]);
        assert_eq!(nearest(&index, &[-1.0, 0.0]), vec![3]);
    }
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
    assert_eq!(retained.count().unwrap(), 2);
}

#[test]
fn private_native_writers_do_not_replace_the_committed_provider_graph() {
    let (connection, mut index) = fixture();
    drop(graph(&index));
    let reader = SQLiteHNSWIndex::open_existing(
        connection.new_session(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
    connection.begin_transaction().unwrap();
    index.add(3, vec![-1.0, 0.0]).unwrap();
    let private = index.snapshot().unwrap();
    loading::RESTORED_GRAPHS.set(0);
    for _ in 0..3 {
        assert_eq!(nearest(&reader, &[1.0, 0.0]), vec![1]);
        assert_eq!(nearest(&index, &[-1.0, 0.0]), vec![3]);
    }
    connection.rollback_transaction().unwrap();
    assert_eq!(nearest(&*private, &[-1.0, 0.0]), vec![3]);
    assert_eq!(graph(&index).count().unwrap(), 2);
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[rstest::rstest]
fn unrelated_native_publication_retains_the_hnsw_generation(
    #[values(false, true)] explicit: bool,
    #[values(false, true)] scalar_index: bool,
    #[values(false, true)] independent_session: bool,
) {
    let (connection, index) = fixture();
    if scalar_index {
        crate::SQLiteDocumentStore::new(connection.clone(), "docs")
            .put(1, [("parent".into(), uqa_core::Value::Int(7))].into())
            .unwrap();
    }
    let retained = graph(&index);
    loading::RESTORED_GRAPHS.set(0);
    let writer = if independent_session {
        connection.new_session()
    } else {
        connection.clone()
    };
    if explicit {
        writer.begin_transaction().unwrap();
    }
    if scalar_index {
        crate::SQLiteBTreeIndexStore::new(writer.clone())
            .replace("docs", &"parent".into(), &[(1, uqa_core::Value::Int(7))])
            .unwrap();
    } else {
        let mut unrelated = SQLiteVectorIndex::new(writer.clone(), "docs", "other", 2);
        unrelated.add(4, vec![0.0, -1.0]).unwrap();
    }
    if explicit {
        writer.commit_transaction().unwrap();
    }
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    assert!(std::ptr::eq(
        &raw const *retained,
        &raw const *graph(&index)
    ));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[test]
fn explicit_commit_certifies_each_unchanged_field_after_later_private_writes() {
    let (connection, mut first) = fixture();
    connection.begin_transaction().unwrap();
    first.add(3, vec![-1.0, 0.0]).unwrap();
    let retained_first = graph(&first);
    let mut second = SQLiteHNSWIndex::new(connection.clone(), "other", "embedding", 2);
    second.add(1, vec![0.0, -1.0]).unwrap();
    second.initialize().unwrap();
    let retained_second = graph(&second);
    loading::RESTORED_GRAPHS.set(0);
    connection.commit_transaction().unwrap();
    assert_eq!(nearest(&first, &[-1.0, 0.0]), vec![3]);
    assert_eq!(nearest(&second, &[0.0, -1.0]), vec![1]);
    assert!(std::ptr::eq(
        &raw const *retained_first,
        &raw const *graph(&first)
    ));
    assert!(std::ptr::eq(
        &raw const *retained_second,
        &raw const *graph(&second)
    ));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[test]
fn rollback_without_another_reader_reuses_the_last_committed_graph() {
    let (connection, mut index) = fixture();
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    connection.begin_transaction().unwrap();
    install_header(&index, 3);
    index.add(3, vec![-1.0, 0.0]).unwrap();
    install_header(&index, 4);
    index.add(4, vec![0.0, -1.0]).unwrap();
    let discarded = index.snapshot().unwrap();
    connection.rollback_transaction().unwrap();
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(graph(&index).count().unwrap(), 2);
    assert_eq!(nearest(&*discarded, &[0.0, -1.0]), vec![4]);
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[test]
fn commit_does_not_certify_a_discarded_savepoint_graph() {
    let (connection, mut index) = fixture();
    let committed = index.snapshot().unwrap();
    assert_eq!(nearest(&*committed, &[1.0, 0.0]), vec![1]);
    connection.begin_transaction().unwrap();
    connection.savepoint("before").unwrap();
    index.add(3, vec![-1.0, 0.0]).unwrap();
    let discarded = index.snapshot().unwrap();
    assert_eq!(nearest(&*discarded, &[-1.0, 0.0]), vec![3]);
    connection.rollback_to_savepoint("before").unwrap();
    let mut unrelated = SQLiteVectorIndex::new(connection.clone(), "other", "embedding", 2);
    unrelated.add(4, vec![0.0, -1.0]).unwrap();
    connection.commit_transaction().unwrap();
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(graph(&index).count().unwrap(), 2);
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
    assert_eq!(nearest(&*committed, &[1.0, 0.0]), vec![1]);
    assert_eq!(nearest(&*discarded, &[-1.0, 0.0]), vec![3]);
}

#[test]
fn rejected_canonical_drift_does_not_certify_a_failed_commits_graph() {
    let (connection, mut index) = fixture();
    connection.begin_transaction().unwrap();
    index.add(3, vec![0.0, -1.0]).unwrap();
    let retained = index.snapshot().unwrap();
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    let mut raw = SQLiteVectorIndex::new(connection.clone(), "docs", "embedding", 2);
    raw.add(1, vec![-1.0, 0.0]).unwrap();
    assert!(connection
        .commit_transaction()
        .unwrap_err()
        .to_string()
        .contains("vector inputs disagree with canonical tensors"));
    connection.rollback_transaction().unwrap();
    assert_eq!(nearest(&index, &[1.0, 0.0]), vec![1]);
    assert_eq!(graph(&index).count().unwrap(), 2);
    assert_eq!(nearest(&*retained, &[1.0, 0.0]), vec![1]);
    assert_eq!(nearest(&*retained, &[0.0, -1.0]), vec![3]);
}

#[test]
fn intervening_peer_commits_require_normal_graph_source_validation() {
    let (connection, mut index) = fixture();
    connection.begin_transaction().unwrap();
    index.add(3, vec![-1.0, 0.0]).unwrap();
    let retained = graph(&index);
    let mut unrelated = SQLiteVectorIndex::new(connection.new_session(), "other", "embedding", 2);
    unrelated.add(4, vec![0.0, -1.0]).unwrap();
    connection.commit_transaction().unwrap();
    loading::RESTORED_GRAPHS.set(0);
    assert_eq!(nearest(&index, &[-1.0, 0.0]), vec![3]);
    assert!(!std::ptr::eq(
        &raw const *retained,
        &raw const *graph(&index)
    ));
    assert_eq!(loading::RESTORED_GRAPHS.get(), 1);
    assert_eq!(retained.count().unwrap(), 3);
}

#[test]
fn shared_native_slots_distinguish_fields_with_equal_table_revisions() {
    let (connection, first) = fixture();
    let mut second = SQLiteHNSWIndex::new(connection.clone(), "docs", "other", 2);
    second.add(9, vec![-1.0, 0.0]).unwrap();
    second.initialize().unwrap();
    assert_eq!(nearest(&first, &[1.0, 0.0]), vec![1]);
    assert_eq!(nearest(&second, &[-1.0, 0.0]), vec![9]);
    let retained_first = graph(&first);
    let retained_second = graph(&second);
    assert!(!std::ptr::eq(
        &raw const *retained_first,
        &raw const *retained_second
    ));
    loading::RESTORED_GRAPHS.set(0);
    for (field, expected) in [("embedding", 1), ("other", 9)] {
        let rebound = SQLiteHNSWIndex::open_existing(
            connection.new_session(),
            "docs",
            field,
            2,
            HNSWIndexParams::default(),
        );
        assert_eq!(nearest(&rebound, &[1.0, 0.0]), vec![expected]);
    }
    assert_eq!(loading::RESTORED_GRAPHS.get(), 0);
}

#[test]
fn provider_registry_does_not_keep_a_closed_graphs_allowance_alive() {
    let (connection, index) = fixture();
    let control = connection.retention_control().unwrap();
    drop(graph(&index));
    assert!(control.memory().used() > 0);
    let rebound = SQLiteHNSWIndex::open_existing(
        connection.new_session(),
        "docs",
        "embedding",
        2,
        HNSWIndexParams::default(),
    );
    assert_eq!(nearest(&rebound, &[1.0, 0.0]), vec![1]);
    drop(index);
    assert!(control.memory().used() > 0);
    drop(rebound);
    assert_eq!(control.memory().used(), 0);
}
