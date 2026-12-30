//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent document writers share the HNSW allocator and graph without losing either input.

use super::*;
use uqa_storage::{
    key_value::{conformance::vector_sum_record, KeyValueHNSWIndex},
    HNSWIndexParams, VectorIndex,
};

#[test]
fn oversized_hnsw_input_preserves_private_and_committed_vectors() {
    let persistence = Persistence::new();
    let store: Arc<dyn KeyValueStore> = Arc::new(persistence.session(64 << 10));
    let mut index =
        KeyValueHNSWIndex::create(store.clone(), "vectors", "v", 2, HNSWIndexParams::default())
            .unwrap();
    index.add(1, vec![1.0, 0.0]).unwrap();
    index.initialize().unwrap();
    for explicit in [false, true] {
        if explicit {
            store.begin_transaction().unwrap();
            index.add(2, vec![0.0, 1.0]).unwrap();
        }
        let before = store.scan_prefix(b"").unwrap();
        let error = index.add_many(1, vec![vec![0.5, 0.5]; 4096]).unwrap_err();
        assert!(matches!(error, StorageBackendError::Memory(_)), "{error}");
        assert_eq!(store.in_transaction(), explicit);
        assert_eq!(store.scan_prefix(b"").unwrap(), before);
        assert_eq!(index.count().unwrap(), if explicit { 2 } else { 1 });
        if explicit {
            store.commit_transaction().unwrap();
        }
    }
    index.add(3, vec![0.5, 0.5]).unwrap();
    assert_eq!(index.count().unwrap(), 3);
}

#[test]
fn independent_hnsw_writers_merge_shared_node_ids_and_preserve_serial_topology() {
    for seed in [0, 16] {
        let persistence = Persistence::new();
        let a: Arc<dyn KeyValueStore> = Arc::new(persistence.session(1 << 20));
        let b = a.open_session().unwrap();
        let reference: Arc<dyn KeyValueStore> = Arc::new(Persistence::new().session(1 << 20));
        let params = HNSWIndexParams::default();
        let mut left = KeyValueHNSWIndex::create(a.clone(), "vectors", "v", 2, params).unwrap();
        let mut serial =
            KeyValueHNSWIndex::create(reference.clone(), "vectors", "v", 2, params).unwrap();
        for document in 1..=seed {
            for index in [&mut left, &mut serial] {
                index.add(document, vec![1.0, document as f32]).unwrap();
            }
        }
        left.initialize().unwrap();
        serial.initialize().unwrap();
        let mut right = KeyValueHNSWIndex::restore(b.clone(), "vectors", "v", 2, params).unwrap();
        let baseline = left.snapshot().unwrap();
        a.begin_transaction().unwrap();
        b.begin_transaction().unwrap();
        left.add_many(101, vec![vec![1.0, 0.0], vec![0.0, 1.0]])
            .unwrap();
        right.add(102, vec![0.5, 0.5]).unwrap();
        let private = left.snapshot().unwrap();
        b.commit_transaction().unwrap();
        assert!(a.in_transaction());
        a.commit_transaction().unwrap();
        serial.add(102, vec![0.5, 0.5]).unwrap();
        serial
            .add_many(101, vec![vec![1.0, 0.0], vec![0.0, 1.0]])
            .unwrap();
        // Topology and canonical records are serial. The aggregate applies
        // the private delta to the winner. Rounding each preview to f64
        // before subtracting its base can change the low bit.
        let mut base = [0.0_f64; 2];
        for document in 1..=seed {
            let y = document as f64;
            let scale = (1.0 + y * y).sqrt().recip();
            base[0] += scale;
            base[1] += y * scale;
        }
        let control = a.retention_control().unwrap();
        let winner = base.map(|sum| sum + 0.5 * 0.5_f64.sqrt().recip());
        let record = |coordinates| {
            vector_sum_record("vectors", "v", seed + 3, coordinates, &control).unwrap()
        };
        let sequential = record(winner.map(|sum| sum + 1.0).to_vec());
        let concurrent = record(
            winner
                .into_iter()
                .zip(base)
                .map(|(current, old)| current + ((old + 1.0) - old))
                .collect(),
        );
        let mut expected = reference.scan_prefix(b"").unwrap();
        let summary = expected
            .iter_mut()
            .find(|(key, _)| *key == sequential.0)
            .unwrap();
        assert_eq!(*summary, sequential);
        *summary = concurrent;
        assert_eq!(a.scan_prefix(b"").unwrap(), expected);
        assert_eq!(left.count().unwrap(), seed as usize + 3);
        assert_eq!(right.count().unwrap(), seed as usize + 3);
        assert_eq!(baseline.count().unwrap(), seed as usize);
        assert_eq!(private.count().unwrap(), seed as usize + 2);
        assert_eq!(
            left.search_knn(&[1.0, 0.0], 100).unwrap().len(),
            seed as usize + 2
        );
    }
}
