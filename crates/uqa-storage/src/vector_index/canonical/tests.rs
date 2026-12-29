//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{hnsw_index::HNSWIndex, vector_index::VectorIndex, StorageBackendError};

#[test]
fn canonical_replacement_comparison_preserves_bits_ordinals_and_empty_tensors() {
    let mut source = HNSWIndex::new(2);
    let vectors = vec![vec![1.0, -0.0], vec![0.0, 2.0]];
    source.add_many(7, vectors.clone()).unwrap();
    let control = StorageReadControl::with_limit(4096);
    assert!(canonical_vectors_equal(&source, 7, &vectors, &control).unwrap());
    assert!(
        !canonical_vectors_equal(&source, 7, &[vec![1.0, 0.0], vec![0.0, 2.0]], &control).unwrap()
    );
    assert!(
        !canonical_vectors_equal(&source, 7, &[vec![2.0, -0.0], vec![0.0, 2.0]], &control).unwrap()
    );
    assert!(!canonical_vectors_equal(
        &source,
        7,
        &[vectors[1].clone(), vectors[0].clone()],
        &control
    )
    .unwrap());
    assert!(!canonical_vectors_equal(&source, 7, &vectors[..1], &control).unwrap());
    assert!(!canonical_vectors_equal(&source, 7, &[], &control).unwrap());
    assert!(!canonical_vectors_equal(&source, 8, &vectors, &control).unwrap());
    assert!(canonical_vectors_equal(&source, 8, &[], &control).unwrap());
    for invalid in [vec![1.0], vec![f32::NAN, 0.0], vec![f32::INFINITY, 0.0]] {
        assert!(canonical_vectors_equal(&source, 7, &[invalid], &control).is_err());
    }
    source.delete(7).unwrap();
    assert!(canonical_vectors_equal(&source, 7, &[], &control).unwrap());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn canonical_replacement_comparison_retains_only_one_vector_and_honors_control() {
    let vectors = vec![vec![1.0; 1024]; 12];
    for mut source in [
        Box::new(HNSWIndex::new(1024)) as Box<dyn VectorIndex>,
        Box::new(crate::vector_index::MemoryVectorIndex::new(1024)),
        Box::new(crate::ivf_index::IVFIndex::new(1024)),
    ] {
        source.add_many(1, vectors.clone()).unwrap();
        let control = StorageReadControl::with_limit(1024 * size_of::<f32>());
        assert!(source
            .matches_document_vectors(1, &vectors, &control)
            .unwrap());
        assert_eq!(control.memory().peak(), control.memory().limit());
        assert_eq!(control.memory().used(), 0);
        let occupied = control.memory().reserve(1).unwrap();
        assert!(matches!(
            source.matches_document_vectors(1, &vectors, &control),
            Err(StorageBackendError::Memory(_))
        ));
        assert_eq!(control.memory().used(), 1);
        drop(occupied);
        control.cancellation().cancel();
        assert!(matches!(
            source.matches_document_vectors(1, &vectors, &control),
            Err(StorageBackendError::Cancelled(_))
        ));
        assert_eq!(control.memory().used(), 0);
    }
}

#[test]
fn restricted_search_only_fetches_requested_documents_and_releases_workspace() {
    use crate::vector_index::{MemoryVectorIndex, VectorReader};

    struct Probed(MemoryVectorIndex);
    impl VectorRead for Probed {
        fn dimensions(&self) -> u32 {
            VectorRead::dimensions(&self.0)
        }
        fn check_control(&self, control: &StorageReadControl) -> StorageBackendResult<()> {
            control.check()
        }
        fn next_document_after(
            &self,
            _: Option<DocId>,
            _: &StorageReadControl,
        ) -> StorageBackendResult<Option<DocId>> {
            panic!("restricted retrieval enumerated the corpus")
        }
        fn document_vector_count(
            &self,
            id: DocId,
            control: &StorageReadControl,
        ) -> StorageBackendResult<u64> {
            assert_ne!(id, 1);
            self.0.document_vector_count(id, control)
        }
        fn read_vector(
            &self,
            id: DocId,
            ordinal: u32,
            control: &StorageReadControl,
        ) -> StorageBackendResult<Option<BudgetedVec<f32>>> {
            assert_ne!(id, 1);
            self.0.read_vector(id, ordinal, control)
        }
    }

    let mut exact = MemoryVectorIndex::new(2);
    exact.add(1, vec![1.0, 0.0]).unwrap();
    exact
        .add_many(2, vec![vec![-1.0, 0.0], vec![-0.0, 4.0]])
        .unwrap();
    exact.add(3, vec![-1.0, 0.0]).unwrap();
    let source = Probed(exact);
    let reader = VectorReader::borrowed(&source);
    let control = StorageReadControl::with_limit(4096);
    {
        let tensor = reader.document(2, &control).unwrap();
        assert_eq!(tensor.len(), 2);
        assert_eq!(tensor[1][0].to_bits(), (-0.0_f32).to_bits());
        assert_eq!(tensor[1][1].to_bits(), 4.0_f32.to_bits());
        let selection = reader
            .search_documents(&[1.0, 0.0], 2, &[3, 2, 2, DocId::MAX], &control)
            .unwrap();
        assert_eq!(
            selection.iter().map(|p| p.doc_id).collect::<Vec<_>>(),
            [2, 3]
        );
    }
    assert_eq!(control.memory().used(), 0);
    let limited = StorageReadControl::with_limit(2 * size_of::<f32>());
    assert!(reader.get(2, 0, &limited).unwrap().is_some());
    assert!(matches!(
        reader.document(2, &limited),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(limited.memory().used(), 0);
}

#[test]
fn point_lookups_borrow_the_registered_owner_and_preserve_retained_values() {
    let registry = crate::memory_capture::MemoryCaptureRegistry::new();
    let mut live = Box::new(crate::vector_index::MemoryVectorIndex::new(16))
        .into_memory_capture(&registry)
        .unwrap();
    let raw = vec![0.25_f32; 16];
    for id in 1..=128 {
        live.add(id, raw.clone()).unwrap();
    }
    let point = StorageReadControl::with_limit(raw.len() * size_of::<f32>());
    {
        let reader = live.vector_reader(&point).unwrap();
        assert_eq!(&*reader.get(64, 0, &point).unwrap().unwrap(), &raw[..]);
        assert!(reader.get(64, 1, &point).unwrap().is_none());
    }
    assert_eq!(point.memory().used(), 0);
    let retained = live.snapshot().unwrap();
    live.delete(64).unwrap();
    assert!(live
        .vector_reader(&point)
        .unwrap()
        .get(64, 0, &point)
        .unwrap()
        .is_none());
    let view = StorageReadControl::with_limit(4096);
    assert_eq!(
        &*retained
            .vector_reader(&view)
            .unwrap()
            .get(64, 0, &view)
            .unwrap()
            .unwrap(),
        &raw[..]
    );
    assert_eq!(view.memory().used(), 0);
}
