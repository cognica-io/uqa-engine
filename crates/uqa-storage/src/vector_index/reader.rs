//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read only the requested canonical documents. A borrow pins a resident index
//! without cloning its graph or postings. An owned reader pins a storage snapshot.

use super::{
    cosine_similarity_controlled, query::TopK, validate_vector_values_controlled, VectorRead,
    VectorReadSnapshot,
};
use crate::{read_control::StorageReadControl, StorageBackendResult};
use uqa_core::{memory::BudgetedVec, DocId, PostingList};

/// A stable view of canonical coordinates, independent of physical index layout.
pub struct VectorReader<'a>(Source<'a>);

enum Source<'a> {
    Borrowed(&'a dyn VectorRead),
    Captured(parking_lot::MappedRwLockReadGuard<'a, dyn VectorRead>),
    Retained(VectorReadSnapshot),
}

impl<'a> VectorReader<'a> {
    pub(super) fn borrowed(source: &'a dyn VectorRead) -> Self {
        Self(Source::Borrowed(source))
    }

    pub(super) fn retain<T: super::VectorIndex + ?Sized>(
        index: &T,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let source = index.vector_read_snapshot(control)?.ok_or_else(|| {
            crate::StorageBackendError::Other("vector index has no canonical reader".into())
        })?;
        Ok(Self(Source::Retained(source)))
    }

    /// Keep the same read lease across all ordinals. Detaching a resident index
    /// here would charge every vector to a one-document lookup.
    pub(super) fn captured(
        index: parking_lot::RwLockReadGuard<'a, Box<dyn super::VectorIndex>>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        match parking_lot::RwLockReadGuard::try_map(index, |index| index.resident_vectors()) {
            Ok(guard) => Ok(Self(Source::Captured(guard))),
            Err(index) => Self::retain(&**index, control),
        }
    }

    fn source(&self) -> &dyn VectorRead {
        match &self.0 {
            Source::Borrowed(source) => *source,
            Source::Captured(source) => &**source,
            Source::Retained(source) => &**source,
        }
    }

    /// Fetch one raw vector. An absent document or ordinal has no value.
    pub fn get(
        &self,
        document: DocId,
        ordinal: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<BudgetedVec<f32>>> {
        let source = self.source();
        source.check_control(control)?;
        let vector = source.read_vector(document, ordinal, control)?;
        if let Some(value) = &vector {
            validate_vector_values_controlled(source.dimensions(), value, Some(control))?;
        }
        source.check_control(control)?;
        Ok(vector)
    }

    /// Return all raw vectors in ordinal order.
    pub fn document(
        &self,
        document: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<BudgetedVec<f32>>> {
        let mut values = BudgetedVec::new(control.memory());
        visit_document(self.source(), document, control, |value| {
            Ok(values.push(value)?)
        })?;
        Ok(values)
    }

    /// Only the supplied documents can occupy a slot. Keep one score per
    /// document even for repeated IDs and multiple vector ordinals.
    pub fn search_documents(
        &self,
        query: &[f32],
        k: usize,
        documents: &[DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        let source = self.source();
        source.check_control(control)?;
        validate_vector_values_controlled(source.dimensions(), query, Some(control))?;
        if k == 0 || documents.is_empty() {
            return Ok(PostingList::new());
        }
        let mut selection = TopK::deduplicating(k, control);
        for &document in documents {
            let (score, _) = score_document(source, document, query, control)?;
            if let Some(score) = score {
                selection.offer_raw(document, score)?;
            }
        }
        selection.finish(control)
    }
}

fn visit_document(
    source: &dyn VectorRead,
    document: DocId,
    control: &StorageReadControl,
    mut accept: impl FnMut(BudgetedVec<f32>) -> StorageBackendResult<()>,
) -> StorageBackendResult<u64> {
    source.check_control(control)?;
    let count = source.document_vector_count(document, control)?;
    if count > u64::from(u32::MAX) + 1 {
        return Err(crate::mvcc::VersionError::InvalidEncoding(
            "fixed vector ordinal count exceeds its identity range",
        )
        .into_storage_error());
    }
    for ordinal in 0..count {
        let vector = source
            .read_vector(document, ordinal as u32, control)?
            .ok_or_else(|| {
                crate::mvcc::VersionError::InvalidEncoding("missing fixed vector ordinal")
                    .into_storage_error()
            })?;
        validate_vector_values_controlled(source.dimensions(), &vector, Some(control))?;
        accept(vector)?;
    }
    source.check_control(control)?;
    Ok(count)
}

pub(crate) fn score_document(
    source: &dyn VectorRead,
    document: DocId,
    query: &[f32],
    control: &StorageReadControl,
) -> StorageBackendResult<(Option<f32>, u64)> {
    let mut best: Option<f32> = None;
    let count = visit_document(source, document, control, |vector| {
        let score = cosine_similarity_controlled(query, &vector, || source.check_control(control))?;
        if best.is_none_or(|best| score.total_cmp(&best).is_gt()) {
            best = Some(score);
        }
        Ok(())
    })?;
    Ok((best, count))
}
