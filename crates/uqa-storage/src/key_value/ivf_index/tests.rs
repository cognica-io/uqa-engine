//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{key_value::MemoryKeyValueStore, IVFIndex};

fn params() -> IVFIndexParams {
    IVFIndexParams {
        nlist: 2,
        nprobe: 2,
        train_threshold: 8,
    }
}

#[test]
fn sequential_ivf_mutations_retain_the_certified_generation() {
    let store = Arc::new(MemoryKeyValueStore::new());
    let mut index = KeyValueIVFIndex::create(store, "items", "vector", 2, params()).unwrap();
    let mut reference = IVFIndex::with_params(2, 2, 2, 8);
    ivf_persistence::RESTORED_INDEXES.set(0);
    for document in 1..=32 {
        let vector = vec![document as f32, 1.0];
        index.add(document, vector.clone()).unwrap();
        reference.add(document, vector).unwrap();
        assert_eq!(
            index.read_index().unwrap().value.count().unwrap(),
            document as usize
        );
        assert_eq!(
            index.search_knn(&[1.0, 1.0], 8).unwrap(),
            reference.search_knn(&[1.0, 1.0], 8).unwrap()
        );
    }
    let retained = index.snapshot().unwrap();
    index
        .add_many(7, vec![vec![-1.0, 0.0], vec![0.0, 1.0]])
        .unwrap();
    reference
        .add_many(7, vec![vec![-1.0, 0.0], vec![0.0, 1.0]])
        .unwrap();
    index.delete(19).unwrap();
    reference.delete(19).unwrap();
    assert_eq!(
        index.search_knn(&[-1.0, 0.0], 8).unwrap(),
        reference.search_knn(&[-1.0, 0.0], 8).unwrap()
    );
    assert!(retained.contains_document(19).unwrap());
    assert!(!index.snapshot().unwrap().contains_document(19).unwrap());
    index.clear().unwrap();
    assert_eq!(index.read_index().unwrap().value.count().unwrap(), 0);
    assert_eq!(retained.count().unwrap(), 32);
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 0);
}

#[test]
fn ivf_candidates_preserve_undo_and_failed_staging() {
    let store = Arc::new(MemoryKeyValueStore::new());
    let mut index =
        KeyValueIVFIndex::create(store.clone(), "items", "vector", 2, params()).unwrap();
    index.add(1, vec![1.0, 0.0]).unwrap();
    store.begin_transaction().unwrap();
    store.savepoint("before").unwrap();
    index.add(2, vec![0.0, 1.0]).unwrap();
    let retained = index.snapshot().unwrap();
    ivf_persistence::RESTORED_INDEXES.set(0);
    assert!(index
        .mutate(IVFMutation::Delete(1), |_, _| Err(other_error(
            "injected staging failure"
        )))
        .is_err());
    assert_eq!(index.read_index().unwrap().value.count().unwrap(), 2);
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 0);
    store.rollback_to_savepoint("before").unwrap();
    assert_eq!(index.read_index().unwrap().value.count().unwrap(), 1);
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 1);
    index.add(3, vec![-1.0, 0.0]).unwrap();
    assert!(!index.snapshot().unwrap().contains_document(2).unwrap());
    assert!(retained.contains_document(2).unwrap());
    store.rollback_transaction().unwrap();
    assert_eq!(index.read_index().unwrap().value.count().unwrap(), 1);
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 2);
}

#[test]
fn cold_cell_projection_does_not_restore_assignment_lists() {
    let store = Arc::new(MemoryKeyValueStore::new());
    let mut writer =
        KeyValueIVFIndex::create(store.clone(), "items", "vector", 2, params()).unwrap();
    for id in 1..=12 {
        writer
            .add(
                id,
                if id % 2 == 0 {
                    vec![1., 0.]
                } else {
                    vec![0., 1.]
                },
            )
            .unwrap();
    }
    writer
        .add_many(2, vec![vec![-1., 0.], vec![0., 0.]])
        .unwrap();
    writer.delete(3).unwrap();
    let read =
        KeyValueIVFIndex::new(store, "items".into(), "vector".into(), 2, params(), true).unwrap();
    let control = crate::read_control::StorageReadControl::with_limit(1 << 20);
    let query = [1., 0.];
    let expected = writer
        .read_index()
        .unwrap()
        .value
        .background_moments(&query, &control)
        .unwrap()
        .unwrap();
    ivf_persistence::RESTORED_INDEXES.set(0);
    let actual = read.background_moments(&query, &control).unwrap().unwrap();
    assert!(matches!(
        actual.second_moment,
        crate::VectorSecondMoment::IVFDirectional(_)
    ));
    assert_eq!(actual, expected);
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 0);
}

#[test]
fn vector_summary_upgrade_replays_only_missing_legacy_data_in_the_open_transaction() {
    use crate::key_value::vector_index::summary;
    use crate::{
        CatalogFacade, KeyValueCatalog, KeyValueStorageBackend, PersistentStorageBackend,
        VectorFieldSchema,
    };

    let store: Arc<dyn KeyValueStore> = Arc::new(MemoryKeyValueStore::new());
    let catalog = KeyValueCatalog::new(Arc::clone(&store));
    let backend = KeyValueStorageBackend::new(Arc::clone(&store));
    let relation = crate::catalog::RelationIdentity::new("public", "items");
    let table = relation.qualified_name();
    catalog.save_schema("public").unwrap();
    catalog
        .save_table(&crate::TableSchema {
            relation,
            security: crate::RelationSecurityRow::legacy("uqa"),
            object_id: [1; 16],
            storage_generation: [1; 16],
            analyzer_json: "{}".into(),
            fts_fields: vec![],
            columns_json: "[]".into(),
            constraints_json: String::new(),
            vector_fields: ["v", "w", "empty"]
                .map(|name| VectorFieldSchema {
                    field: name.into(),
                    dimensions: 2,
                })
                .to_vec(),
        })
        .unwrap();

    let mut index = KeyValueIVFIndex::create(Arc::clone(&store), &table, "v", 2, params()).unwrap();
    let mut exact = KeyValueVectorIndex::new(Arc::clone(&store), &table, "w", 2);
    for id in 1..=12 {
        let value = if id % 2 == 0 {
            vec![3., 0.]
        } else {
            vec![0., 4.]
        };
        index.add(id, value.clone()).unwrap();
        exact.add(id, value).unwrap();
    }
    let control = crate::read_control::StorageReadControl::with_limit(1 << 20);
    let query = [0., 1.];
    let expected = index.background_moments(&query, &control).unwrap().unwrap();
    assert!(matches!(
        expected.second_moment,
        crate::VectorSecondMoment::IVFDirectional(_)
    ));
    let exact_expected = exact.background_moments(&query, &control).unwrap();
    let prefix = ivf_centroid_prefix(&table, "v").unwrap();
    let assigned = ivf_assignment_prefix(&table, "v").unwrap();
    let assignments = store.scan_prefix(&assigned).unwrap();
    let centroids = store.scan_prefix(&prefix).unwrap();
    for (key, bytes) in &centroids {
        let (cell, raw) = crate::ivf_index::IVFCellMoments::decode(bytes).unwrap();
        assert!(cell.is_some());
        store.put(key, raw).unwrap();
    }
    let old = store.scan_prefix(&prefix).unwrap();
    for name in ["v", "w"] {
        store.delete(&summary::key(&table, name).unwrap()).unwrap();
    }

    store.begin_transaction().unwrap();
    backend.migrate_vector_storage(&catalog).unwrap();
    assert_eq!(
        index.background_moments(&query, &control).unwrap(),
        Some(expected)
    );
    assert_eq!(
        exact.background_moments(&query, &control).unwrap(),
        exact_expected
    );
    store.rollback_transaction().unwrap();
    assert_eq!(store.scan_prefix(&prefix).unwrap(), old);
    assert!(store
        .get(&summary::key(&table, "w").unwrap())
        .unwrap()
        .is_none());

    store.begin_transaction().unwrap();
    backend.migrate_vector_storage(&catalog).unwrap();
    store.commit_transaction().unwrap();
    assert_eq!(store.scan_prefix(&assigned).unwrap(), assignments);
    assert_eq!(store.scan_prefix(&prefix).unwrap(), centroids);
    assert!(store
        .get(&summary::key(&table, "empty").unwrap())
        .unwrap()
        .is_none());

    ivf_persistence::RESTORED_INDEXES.set(0);
    store.begin_transaction().unwrap();
    backend.migrate_vector_storage(&catalog).unwrap();
    store.commit_transaction().unwrap();
    assert_eq!(ivf_persistence::RESTORED_INDEXES.get(), 0);
    index.delete(1).unwrap();
    assert_eq!(
        index
            .background_moments(&query, &control)
            .unwrap()
            .unwrap()
            .vector_count,
        11
    );
}
