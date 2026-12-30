//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact readers retain canonical vectors and their allowance independently of the live session.

use std::sync::Arc;

use uqa_core::{
    memory::{Budgeted, BudgetedVec},
    DocId, Payload, PostingEntry, PostingList,
};

use crate::read_control::StorageReadControl;
use crate::vector_index::{
    cosine_similarity_controlled, query::TopK, validate_vector_values, VectorIndex,
};
use crate::{StorageBackendError, StorageBackendResult};
use sha2::{Digest, Sha256};

mod builder;
mod canonical;
pub use builder::RetainedVectorIndexBuilder;

pub(crate) type VectorEntries = Vec<(DocId, u32, Vec<f32>)>;

/// An immutable exact index whose vector buffers and read workspace share the original retention allowance.
#[derive(Clone)]
pub struct RetainedVectorIndex {
    background: super::SharedUnitSum,
    entries: Arc<Budgeted<VectorEntries>>,
    dimensions: u32,
    index_kind: &'static str,
    control: StorageReadControl,
    fingerprint: [u8; 32],
}

impl RetainedVectorIndex {
    pub(crate) fn from_entries(
        entries: Budgeted<VectorEntries>,
        dimensions: u32,
        index_kind: &'static str,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        let mut background = super::SharedUnitSum::default();
        let mut digest = Sha256::new();
        digest.update(b"uqa-retained-vector-values-v1\0");
        digest.update(dimensions.to_le_bytes());
        for (document, ordinal, vector) in entries.iter() {
            control.check()?;
            if super::UnitVectorSum::materialized(entries.len() as u128) {
                background
                    .edit(dimensions, control.memory())?
                    .insert(vector);
            }
            digest.update(document.to_le_bytes());
            digest.update(ordinal.to_le_bytes());
            digest.update((vector.len() as u64).to_le_bytes());
            for chunk in vector.chunks(1024) {
                control.check()?;
                for value in chunk {
                    digest.update(value.to_bits().to_le_bytes());
                }
            }
        }
        Ok(Self {
            background,
            entries: entries.into_shared()?,
            dimensions,
            index_kind,
            control: control.clone(),
            fingerprint: digest.finalize().into(),
        })
    }

    fn operands(&self) -> impl Iterator<Item = &[f32]> {
        self.entries.iter().map(|(_, _, vector)| vector.as_slice())
    }

    fn visit_scores(
        &self,
        query: &[f32],
        mut visit: impl FnMut(DocId, f32) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        for vectors in self.entries.chunk_by(|a, b| a.0 == b.0) {
            self.control.check()?;
            let mut best =
                cosine_similarity_controlled(query, &vectors[0].2, || self.control.check())?;
            for (_, _, vector) in &vectors[1..] {
                let score = cosine_similarity_controlled(query, vector, || self.control.check())?;
                if score.total_cmp(&best).is_gt() {
                    best = score;
                }
            }
            visit(vectors[0].0, best)?;
        }
        self.control.check()
    }

    fn scores(
        &self,
        query: &[f32],
        threshold: f32,
    ) -> StorageBackendResult<BudgetedVec<(DocId, f32)>> {
        let mut scores = BudgetedVec::new(self.control.memory());
        self.visit_scores(query, |document, score| {
            if score >= threshold {
                scores.push((document, score))?;
            }
            Ok(())
        })?;
        Ok(scores)
    }

    fn postings(&self, scores: &[(DocId, f32)]) -> StorageBackendResult<PostingList> {
        let mut postings = BudgetedVec::new(self.control.memory());
        postings.reserve(scores.len())?;
        for &(doc_id, score) in scores {
            self.control.check()?;
            postings.push(PostingEntry::new(
                doc_id,
                Payload::with_score(f64::from(score)),
            ))?;
        }
        let (postings, _memory) = postings.into_parts();
        Ok(PostingList::from_sorted_unchecked(postings))
    }
}

impl VectorIndex for RetainedVectorIndex {
    fn contains_document(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        self.control.check()?;
        Ok(self
            .entries
            .binary_search_by_key(&doc_id, |entry| entry.0)
            .is_ok())
    }

    fn dimensions(&self) -> u32 {
        self.dimensions
    }
    fn background_moments(
        &self,
        query: &[f32],
        control: &crate::read_control::StorageReadControl,
    ) -> crate::StorageBackendResult<Option<crate::vector_index::VectorBackgroundMoments>> {
        self.control.check()?;
        self.background
            .value()
            .exact_moments(self.operands(), self.dimensions, query, control)
    }

    fn index_kind(&self) -> &'static str {
        self.index_kind
    }
    fn add(&mut self, _: DocId, _: Vec<f32>) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn add_many(&mut self, _: DocId, _: Vec<Vec<f32>>) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn delete(&mut self, _: DocId) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn initialize(&mut self) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn search_knn(&self, query: &[f32], k: usize) -> StorageBackendResult<PostingList> {
        self.control.check()?;
        validate_vector_values(self.dimensions, query)?;
        if k == 0 {
            return Ok(PostingList::new());
        }
        let mut selected = TopK::new(k, &self.control);
        self.visit_scores(query, |document, score| selected.offer_raw(document, score))?;
        selected.finish(&self.control)
    }
    fn search_threshold(&self, query: &[f32], threshold: f32) -> StorageBackendResult<PostingList> {
        self.control.check()?;
        validate_vector_values(self.dimensions, query)?;
        if !threshold.is_finite() {
            return Err(StorageBackendError::Other(format!(
                "vector similarity threshold must be finite, got {threshold}"
            )));
        }
        let scores = self.scores(query, threshold)?;
        self.postings(&scores)
    }
    fn count(&self) -> StorageBackendResult<usize> {
        self.control.check()?;
        Ok(self.entries.len())
    }
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn VectorIndex>> {
        Ok(Arc::new(self.clone()))
    }

    fn vector_read_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<super::VectorReadSnapshot>> {
        self.control.check()?;
        control.check()?;
        Ok(Some(
            Budgeted::new(self.clone(), self.control.memory().empty_reservation()).into_shared()?,
        ))
    }
}

fn read_only() -> StorageBackendError {
    StorageBackendError::Other("cannot write a retained vector snapshot".into())
}

#[cfg(test)]
mod tests;
