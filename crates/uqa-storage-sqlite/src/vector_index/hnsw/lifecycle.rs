//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `VectorIndex` lifecycle implementation for persistent HNSW.

use std::sync::Arc;

use uqa_core::{DocId, PostingList};

use super::SQLiteHNSWIndex;
use uqa_storage::vector_index::VectorIndex;
use uqa_storage::StorageBackendResult;

impl VectorIndex for SQLiteHNSWIndex {
    fn background_moments(
        &self,
        query: &[f32],
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::vector_index::VectorBackgroundMoments>> {
        self.persistent.background_moments(query, control)
    }

    fn contains_document(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        self.persistent.contains_document(doc_id)
    }

    fn dimensions(&self) -> u32 {
        self.persistent.dimensions
    }

    fn index_kind(&self) -> &'static str {
        "hnsw"
    }

    fn physical_configuration(&self) -> Option<uqa_storage::VectorIndexSpec> {
        Some(uqa_storage::VectorIndexSpec::HNSW(self.params))
    }

    fn add(&mut self, doc_id: DocId, vector: Vec<f32>) -> StorageBackendResult<()> {
        self.add_many(doc_id, vec![vector])
    }

    fn add_many(&mut self, doc_id: DocId, vectors: Vec<Vec<f32>>) -> StorageBackendResult<()> {
        self.replace_document(doc_id, vectors)
    }

    fn delete(&mut self, doc_id: DocId) -> StorageBackendResult<()> {
        self.delete_document(doc_id)
    }

    fn clear(&mut self) -> StorageBackendResult<()> {
        self.clear_graph()
    }

    fn search_knn(&self, query: &[f32], k: usize) -> StorageBackendResult<PostingList> {
        self.search_top_k(query, k)
    }

    fn search_threshold(&self, query: &[f32], threshold: f32) -> StorageBackendResult<PostingList> {
        self.persistent.search_threshold(query, threshold)
    }

    fn count(&self) -> StorageBackendResult<usize> {
        self.persistent.count()
    }

    fn initialize(&mut self) -> StorageBackendResult<()> {
        self.initialize_graph()
    }

    fn snapshot(&self) -> StorageBackendResult<Arc<dyn VectorIndex>> {
        if let Some(mut snapshot) = self.native_snapshot()? {
            if self.persistent.retained.is_none() {
                snapshot.graph = self.graph.retained();
            }
            // The retained native view already fixes canonical vectors and graph records. Loading the graph here would hydrate every captured index, including indexes the query never searches.
            match snapshot.load_meta()? {
                Some((dimensions, params, _, _)) => {
                    snapshot.validate_header(dimensions, params)?;
                }
                None if self.require_persisted_graph => {
                    return Err(super::mutation::missing_metadata(self));
                }
                None => {}
            }
            return Ok(Arc::new(snapshot));
        }
        if let Some(cached) = self.graph_snapshot()? {
            cached.graph.snapshot()
        } else if self.require_persisted_graph {
            Err(super::mutation::missing_metadata(self))
        } else {
            self.persistent.snapshot()
        }
    }
    fn vector_read_snapshot(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::vector_index::VectorReadSnapshot>> {
        self.persistent.vector_read_snapshot(control)
    }
}
