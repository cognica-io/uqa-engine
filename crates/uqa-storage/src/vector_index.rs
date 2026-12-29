//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Vector index abstraction and an in-memory brute-force fallback.
//!
//! Operators (`KNNOperator`, `VectorSimilarityOperator`,
//! `QueryPoolVectorScoreOperator`) depend only on this trait. IVF and HNSW
//! backends slot in by implementing the same surface.

use std::sync::Arc;

use uqa_core::{DocId, PostingList};

use crate::{StorageBackendError, StorageBackendResult};

mod background;
pub(crate) use background::{inverse_norm, SelectedUnitSum, SpillableUnitSum};
pub use background::{migrate_field_summaries, SharedUnitSum};
pub use background::{UnitVectorSum, VectorBackgroundMoments, VectorSecondMoment};
mod canonical;
pub(crate) mod capture;
pub use capture::VectorIndexCapture;
mod collection;
mod config;
mod cosine;
pub mod image;
mod memory;
mod memory_snapshot;
mod memory_state;
mod reader;
pub use memory::MemoryVectorIndex;
pub(crate) use reader::score_document;
pub use reader::VectorReader;
pub mod query;
pub use query::statistics::{DiskANNExecutionRoute, DiskANNExecutionStats, VectorQueryResult};
pub(crate) mod retained;

pub(crate) use canonical::{
    canonical_vectors_equal, copy_vector, decode_vector_coordinates, ordinal_count,
    selected_fingerprint,
};
pub use canonical::{decode_vector_bytes, SelectedVectorRead, VectorRead, VectorReadSnapshot};
pub use collection::{
    CapturedVectorIndexes, LiveVectorIndexesMut, MemoryVectorIndexesBuilder,
    PersistentVectorIndexesBuilder, RetainedVectorIndexesBuilder, VectorIndexSource, VectorIndexes,
    VectorIndexesIter, VectorSourcePublication,
};
pub use config::{
    DiskANNAlpha, DiskANNIndexParams, HNSWIndexParams, IVFIndexParams, VectorIndexOpenMode,
    VectorIndexSpec,
};
pub(crate) use cosine::cosine_similarity_controlled;
pub use cosine::{
    cosine_similarity, cosine_similarity_with_norms, cosine_similarity_with_query_norm, vector_norm,
};
pub use retained::{RetainedVectorIndex, RetainedVectorIndexBuilder};

#[cfg(test)]
mod physical_snapshots;

pub fn validate_vector_values(dimensions: u32, vector: &[f32]) -> StorageBackendResult<()> {
    validate_vector_values_controlled(dimensions, vector, None)
}

/// Validate canonical dimensions and finite coordinates with periodic cancellation checks.
pub fn validate_vector_values_controlled(
    dimensions: u32,
    vector: &[f32],
    control: Option<&crate::read_control::StorageReadControl>,
) -> StorageBackendResult<()> {
    crate::image_io::work::inline(validate_vector_values_from(
        dimensions,
        vector,
        control,
        &mut (),
    ))
}

pub(crate) async fn validate_vector_values_from(
    dimensions: u32,
    vector: &[f32],
    control: Option<&crate::read_control::StorageReadControl>,
    work: &mut (impl crate::image_io::work::Work + Send),
) -> StorageBackendResult<()> {
    if let Some(control) = control {
        control.check()?;
    }
    validate_vector_dimensions(dimensions, vector.len())?;
    validate_vector_components_from(vector, 0, control, work).await
}

pub(crate) fn validate_vector_dimensions(
    dimensions: u32,
    length: usize,
) -> StorageBackendResult<()> {
    let dimensions = usize::try_from(dimensions).map_err(|_| {
        StorageBackendError::Other(format!(
            "vector dimension {dimensions} exceeds the platform usize range"
        ))
    })?;
    if length != dimensions {
        return Err(StorageBackendError::Other(format!(
            "vector dimension mismatch: expected {dimensions}, got {length}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_vector_components_controlled(
    vector: &[f32],
    offset: usize,
    control: Option<&crate::read_control::StorageReadControl>,
) -> StorageBackendResult<()> {
    crate::image_io::work::inline(validate_vector_components_from(
        vector,
        offset,
        control,
        &mut (),
    ))
}

async fn validate_vector_components_from(
    vector: &[f32],
    offset: usize,
    control: Option<&crate::read_control::StorageReadControl>,
    work: &mut (impl crate::image_io::work::Work + Send),
) -> StorageBackendResult<()> {
    for (index, value) in vector.iter().copied().enumerate() {
        if index.is_multiple_of(1024) {
            work.checkpoint().await?;
            if let Some(control) = control {
                control.check()?;
            }
        }
        if !value.is_finite() {
            let index = offset + index;
            return Err(StorageBackendError::Other(format!(
                "vector component {index} must be finite, got {value}"
            )));
        }
    }
    Ok(())
}

fn checked_vector_count(count: u128) -> StorageBackendResult<usize> {
    usize::try_from(count).map_err(|_| StorageBackendError::Other("vector count overflow".into()))
}

pub(crate) fn validate_threshold(threshold: f32) -> StorageBackendResult<()> {
    if threshold.is_finite() {
        Ok(())
    } else {
        Err(StorageBackendError::Other(format!(
            "vector similarity threshold must be finite, got {threshold}"
        )))
    }
}

pub fn select_top_k_scored(scored: &mut Vec<(DocId, f32)>, k: usize) {
    if scored.len() > k {
        scored.select_nth_unstable_by(k, |a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
    }
}

/// Reduce two tensor element scores, ignoring a single NaN. Mixed signed zeros select +0, as in the score ordering used by top-k; two negative zeros retain their sign.
pub(crate) fn maximum_tensor_score(left: f32, right: f32) -> f32 {
    if left == 0.0 && right == 0.0 {
        // IEEE addition keeps the negative sign only when both zeros are negative.
        left + right
    } else {
        left.max(right)
    }
}

/// Collapse tensor-vector scores to the best score for each document without
/// allocating one tree node per candidate. The final sort performed by each
/// caller restores the posting-list invariant after top-k selection.
pub(crate) fn deduplicate_scored_values(scored: &mut [(DocId, f32)]) -> usize {
    if scored.len() < 2 {
        return scored.len();
    }
    scored.sort_unstable_by_key(|(doc_id, _)| *doc_id);
    let mut write = 1;
    for read in 1..scored.len() {
        let (doc_id, score) = scored[read];
        if scored[write - 1].0 == doc_id {
            scored[write - 1].1 = maximum_tensor_score(scored[write - 1].1, score);
        } else {
            scored[write] = (doc_id, score);
            write += 1;
        }
    }
    write
}

pub trait VectorIndex: Send + Sync {
    /// Transfer a writable memory index into its owning capture boundary before publication. Each concrete owner selects admission appropriate to its interior mutations. Unsupported providers reject this capability without changing their state.
    fn into_memory_capture(
        self: Box<Self>,
        _registry: &crate::memory_capture::MemoryCaptureRegistry,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        Err(StorageBackendError::Other(
            "memory capture registration is not supported by this vector owner".into(),
        ))
    }

    /// Register a private native image while admitting every new source allocation under its input allowance. The completed owner does not retain input cancellation for ordinary mutations.
    fn into_memory_capture_with_control(
        self: Box<Self>,
        _registry: &crate::memory_capture::MemoryCaptureRegistry,
        _control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        Err(StorageBackendError::Other(
            "controlled memory capture registration is not supported by this vector owner".into(),
        ))
    }

    fn memory_capture(&self) -> Option<&dyn VectorIndexCapture> {
        None
    }

    /// Retain an export-only source. The returned type exposes no query that could retrain an IVF snapshot. The enclosing Engine owner still establishes the committed cut before this capture.
    fn capture_image_with_control(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<image::VectorImageSnapshot> {
        image::VectorImageSnapshot::from_index(self.snapshot_with_control(control)?, control)
    }

    /// Borrow a resumable evaluated image. Unsupported owners reject without buffering the synchronous writer or replaying source traversal. A captured owner must preserve its original cancellation throughout the reader's lifetime.
    fn image_reader<'a>(
        &'a self,
        control: &'a crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::image_io::ImageReader<'a>> {
        control.check()?;
        Err(StorageBackendError::Other(
            "resumable vector image output is not supported by this backend".into(),
        ))
    }

    /// Stream this selected memory index's evaluated image. Unsupported owners reject the capability before output. Committed source capture and complete database activation belong to the enclosing backup lifecycle.
    fn write_image(
        &self,
        _output: &mut dyn std::io::Write,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<u64> {
        control.check()?;
        Err(StorageBackendError::Other(
            "vector image output is not supported by this backend".into(),
        ))
    }

    /// All canonical vector ordinals in this generation contribute, even if the search probes only a subset.
    fn background_moments(
        &self,
        query: &[f32],
        control: &crate::read_control::StorageReadControl,
    ) -> crate::StorageBackendResult<Option<crate::vector_index::VectorBackgroundMoments>> {
        control.check()?;
        validate_vector_values_controlled(self.dimensions(), query, Some(control))?;
        Err(StorageBackendError::Other(
            "this vector index does not provide background moments".into(),
        ))
    }

    fn dimensions(&self) -> u32;
    fn index_kind(&self) -> &'static str {
        "vector"
    }
    /// The handle's declared physical method and parameters, without loading index state. This is not a generation or freshness check; providers without this metadata return `None`.
    fn physical_configuration(&self) -> Option<VectorIndexSpec> {
        None
    }
    /// Whether the selected physical index owns a `DiskANN` generation.
    fn is_diskann(&self) -> bool {
        matches!(
            self.physical_configuration(),
            Some(VectorIndexSpec::DiskANN(_))
        )
    }
    /// Metadata from the actual selected physical/canonical view, without executing a logical vector query. Unsupported methods return None.
    fn diskann_query_metadata(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<crate::diskann_index::DiskANNQueryMetadata>> {
        control.check()?;
        Ok(None)
    }
    fn add(&mut self, doc_id: DocId, vector: Vec<f32>) -> StorageBackendResult<()>;
    fn add_many(&mut self, doc_id: DocId, vectors: Vec<Vec<f32>>) -> StorageBackendResult<()>;
    fn delete(&mut self, doc_id: DocId) -> StorageBackendResult<()>;
    fn clear(&mut self) -> StorageBackendResult<()>;
    fn search_knn(&self, query: &[f32], k: usize) -> StorageBackendResult<PostingList>;
    fn search_threshold(&self, query: &[f32], threshold: f32) -> StorageBackendResult<PostingList>;
    /// Request a controlled search. The default checks cancellation and delegates to the provider's existing read boundary; in-memory physical algorithms override it to charge query workspace to the supplied allowance.
    fn search_knn_with_control(
        &self,
        query: &[f32],
        k: usize,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        control.check()?;
        self.search_knn(query, k)
    }
    /// Controlled threshold search keeps the same result and caller-owned posting boundary as ordinary search.
    fn search_threshold_with_control(
        &self,
        query: &[f32],
        threshold: f32,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        control.check()?;
        self.search_threshold(query, threshold)
    }
    /// Run one KNN invocation and retain its measured work when supported. An optional invoking control preserves the existing controlled-search boundary; absence preserves ordinary provider dispatch. Unsupported providers execute once and return no report.
    fn search_knn_with_statistics(
        &self,
        query: &[f32],
        k: usize,
        control: Option<&crate::read_control::StorageReadControl>,
    ) -> StorageBackendResult<VectorQueryResult> {
        match control {
            Some(control) => self.search_knn_with_control(query, k, control),
            None => self.search_knn(query, k),
        }
        .map(VectorQueryResult::unmeasured)
    }
    /// Return exact threshold results and optional work from their one invocation. Report support must not introduce an additional scan or weaken the original provider's controls.
    fn search_threshold_with_statistics(
        &self,
        query: &[f32],
        threshold: f32,
        control: Option<&crate::read_control::StorageReadControl>,
    ) -> StorageBackendResult<VectorQueryResult> {
        match control {
            Some(control) => self.search_threshold_with_control(query, threshold, control),
            None => self.search_threshold(query, threshold),
        }
        .map(VectorQueryResult::unmeasured)
    }
    fn count(&self) -> StorageBackendResult<usize>;

    /// Test canonical membership at this handle's visibility boundary without searching or materializing the corpus. Empty tensor replacements have no membership. This is a maintenance probe, not a logical query observation.
    fn contains_document(&self, _doc_id: DocId) -> StorageBackendResult<bool> {
        Err(StorageBackendError::Other(
            "canonical vector membership is not supported by this backend".into(),
        ))
    }

    /// Build any auxiliary physical metadata required by this index from its
    /// current vector contents. Brute-force indexes need no extra work;
    /// persistent IVF and HNSW implementations use this during explicit
    /// index creation, while restore paths deliberately skip it.
    fn initialize(&mut self) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Read-only handle suitable for an `ExecutionContext`.
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn VectorIndex>>;

    /// Capture using the caller's retention allowance and cancellation. Owners that copy index data override this method to reserve construction before allocation. The default preserves the provider's existing snapshot and its independently retained control.
    fn snapshot_with_control(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Arc<dyn VectorIndex>> {
        control.check()?;
        self.snapshot()
    }

    /// Borrow an opaque retained `DiskANN` canonical source for evaluated document replacements. Capturing metadata does not execute or observe a vector query; other physical methods leave this capability absent.
    fn diskann_read_snapshot(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<crate::diskann_index::DiskANNReadSnapshot>> {
        control.check()?;
        Ok(None)
    }

    /// Retain the actual canonical values independently of physical mutation provenance. Capturing this source is metadata access, not a logical vector query.
    fn vector_read_snapshot(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<VectorReadSnapshot>> {
        self.diskann_read_snapshot(control)?
            .map(|source| {
                uqa_core::memory::Budgeted::new(source, control.memory().empty_reservation())
                    .into_shared()
                    .map(|source| source as VectorReadSnapshot)
                    .map_err(Into::into)
            })
            .transpose()
    }

    /// Direct access to resident values under an existing shared borrow.
    fn resident_vectors(&self) -> Option<&(dyn VectorRead + 'static)> {
        None
    }

    /// Borrow the resident values or retain the storage generation selected for the operation.
    fn vector_reader(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<VectorReader<'_>> {
        control.check()?;
        match self.resident_vectors() {
            Some(source) => Ok(VectorReader::borrowed(source)),
            None => VectorReader::retain(self, control),
        }
    }

    /// Check whether a SQL replacement can retain this document's canonical vectors. Unsupported providers return false and keep the normal replacement path. Resident indexes borrow their canonical data directly.
    fn matches_document_vectors(
        &self,
        document: DocId,
        vectors: &[Vec<f32>],
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<bool> {
        if let Some(source) = self.resident_vectors() {
            return canonical_vectors_equal(source, document, vectors, control);
        }
        self.vector_read_snapshot(control)?
            .map_or(Ok(false), |source| {
                canonical_vectors_equal(source.as_ref(), document, vectors, control)
            })
    }

    /// Keep this selected physical `DiskANN` generation while reading a different fixed canonical field view. The query owner verifies raw coverage without inventing mutation origins.
    fn snapshot_with_vector_read(
        &self,
        _source: VectorReadSnapshot,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<Arc<dyn VectorIndex>>> {
        control.check()?;
        Ok(None)
    }

    /// Retain this physical `DiskANN` generation with the selected actual canonical replacements. Wrappers preserve their original read observation and retention boundary on the returned index. Unsupported methods return None without changing physical selection.
    fn snapshot_with_diskann_changes(
        &self,
        _changes: &crate::diskann_index::DiskANNReadChanges,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<Arc<dyn VectorIndex>>> {
        control.check()?;
        Ok(None)
    }

    /// Independent writable copy used by in-memory engine rollback. The
    /// default keeps third-party and persistent implementations source
    /// compatible; only indexes hosted by a memory engine need to support it.
    fn writable_snapshot(&self) -> StorageBackendResult<Box<dyn VectorIndex>> {
        Err(StorageBackendError::Other(
            "writable vector-index snapshots are not supported by this backend".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_membership_tracks_tensor_replacement_and_retained_snapshots() {
        let indexes: [Box<dyn VectorIndex>; 3] = [
            Box::new(MemoryVectorIndex::new(2)),
            Box::new(crate::IVFIndex::new(2)),
            Box::new(crate::HNSWIndex::new(2)),
        ];
        for mut index in indexes {
            assert!(!index.contains_document(1).unwrap());
            index
                .add_many(1, vec![vec![1.0, 0.0], vec![0.0, 1.0]])
                .unwrap();
            let retained = index.snapshot().unwrap();
            assert!(index.contains_document(1).unwrap());
            assert!(!index.contains_document(2).unwrap());
            index.add_many(1, Vec::new()).unwrap();
            assert!(!index.contains_document(1).unwrap());
            assert!(retained.contains_document(1).unwrap());
            index.add(1, vec![0.5, 0.5]).unwrap();
            index.delete(1).unwrap();
            assert!(!index.contains_document(1).unwrap());
        }
    }

    fn approx_eq(a: f32, b: f32, eps: f32) {
        assert!((a - b).abs() < eps, "expected {a} ~ {b} within {eps}");
    }

    #[test]
    fn cosine_identity_is_one() {
        let v = vec![1.0, 2.0, 3.0];
        approx_eq(cosine_similarity(&v, &v), 1.0, 1e-6);
    }

    #[test]
    fn vector_count_overflow_is_reported() {
        let error = checked_vector_count(usize::MAX as u128 + 1).unwrap_err();
        assert!(error.to_string().contains("vector count overflow"));
    }

    #[test]
    fn cosine_orthogonal_is_zero() {
        let a = vec![1.0, 0.0];
        let b = vec![0.0, 1.0];
        approx_eq(cosine_similarity(&a, &b), 0.0, 1e-6);
    }

    #[test]
    fn cosine_zero_norm_is_zero() {
        let a = vec![0.0, 0.0];
        let b = vec![1.0, 1.0];
        approx_eq(cosine_similarity(&a, &b), 0.0, 1e-6);
    }

    #[test]
    fn knn_orders_by_similarity_descending_then_doc_id() {
        let mut idx = MemoryVectorIndex::new(2);
        idx.add(1, vec![1.0, 0.0]).unwrap();
        idx.add(2, vec![0.5, 0.5]).unwrap();
        idx.add(3, vec![0.0, 1.0]).unwrap();
        let pl = idx.search_knn(&[1.0, 0.0], 2).unwrap();
        let docs: Vec<_> = pl.iter().map(|e| e.doc_id).collect();
        // posting list is doc_id-sorted but the top-2 should be {1, 2}.
        assert_eq!(docs, vec![1, 2]);
        let entry1 = pl.get_entry(1).unwrap();
        let entry2 = pl.get_entry(2).unwrap();
        assert!(entry1.payload.score > entry2.payload.score);
    }

    #[test]
    fn partial_top_k_keeps_deterministic_doc_id_ties() {
        let mut scored = vec![(10, 0.5), (3, 0.9), (1, 0.9), (8, 0.7), (2, 0.1)];
        select_top_k_scored(&mut scored, 2);
        scored.sort_by_key(|(doc_id, _)| *doc_id);
        assert_eq!(scored, vec![(1, 0.9), (3, 0.9)]);
    }

    #[test]
    fn precomputed_norm_cosine_matches_reference_bits() {
        let a = [0.25, -3.0, 1.5, 8.0];
        let b = [2.0, 0.75, -4.0, 0.5];
        let expected = cosine_similarity(&a, &b);
        let actual = cosine_similarity_with_norms(&a, &b, vector_norm(&a), vector_norm(&b));
        assert_eq!(actual.to_bits(), expected.to_bits());
    }

    #[test]
    fn score_deduplication_keeps_best_tensor_vector() {
        let mut scored = vec![(7, 0.3), (2, 0.8), (7, 0.9), (2, 0.4), (9, -0.2)];
        let count = deduplicate_scored_values(&mut scored);
        scored.truncate(count);
        assert_eq!(scored, vec![(2, 0.8), (7, 0.9), (9, -0.2)]);
    }

    #[test]
    fn threshold_filters_below_cutoff() {
        let mut idx = MemoryVectorIndex::new(2);
        idx.add(1, vec![1.0, 0.0]).unwrap();
        idx.add(2, vec![0.5, 0.5]).unwrap();
        idx.add(3, vec![0.0, 1.0]).unwrap();
        let pl = idx.search_threshold(&[1.0, 0.0], 0.5).unwrap();
        let docs: Vec<_> = pl.iter().map(|e| e.doc_id).collect();
        assert_eq!(docs, vec![1, 2]);
    }

    #[test]
    fn delete_removes_vector() {
        let mut idx = MemoryVectorIndex::new(2);
        idx.add(1, vec![1.0, 0.0]).unwrap();
        idx.delete(1).unwrap();
        assert_eq!(idx.count().unwrap(), 0);
    }

    #[test]
    fn non_finite_vectors_queries_and_thresholds_are_errors() {
        let mut idx = MemoryVectorIndex::new(2);
        assert!(idx.add(1, vec![f32::NAN, 0.0]).is_err());
        idx.add(1, vec![1.0, 0.0]).unwrap();
        assert!(idx.search_knn(&[f32::INFINITY, 0.0], 1).is_err());
        assert!(idx
            .search_threshold(&[1.0, 0.0], f32::NEG_INFINITY)
            .is_err());
    }
}
