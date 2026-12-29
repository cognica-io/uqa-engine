//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Raw tensor reads remain independent of training, centroids and probe selection.

use super::IVFIndex;
use crate::{
    read_control::StorageReadControl,
    vector_index::{copy_vector, ordinal_count, VectorRead},
    StorageBackendResult,
};
use std::ops::Bound::{Excluded, Unbounded};
use uqa_core::{memory::BudgetedVec, DocId};

impl VectorRead for IVFIndex {
    fn unit_vector_sum(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> crate::StorageBackendResult<crate::vector_index::SharedUnitSum> {
        self.check_control(control)?;
        crate::vector_index::SharedUnitSum::copy_from(
            &self.data.read_with_control(control)?.background.sum,
            control,
        )
    }
    fn check_control(&self, control: &StorageReadControl) -> StorageBackendResult<()> {
        control.check()
    }
    fn dimensions(&self) -> u32 {
        self.data.read().dimensions
    }
    fn next_document_after(
        &self,
        after: Option<DocId>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<DocId>> {
        control.check()?;
        Ok(self
            .data
            .read_with_control(control)?
            .vectors
            .range((
                after.map_or(Unbounded, |document| Excluded((document, u32::MAX))),
                Unbounded,
            ))
            .next()
            .map(|(key, _)| key.0))
    }
    fn document_vector_count(
        &self,
        document: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        ordinal_count(
            self.data
                .read_with_control(control)?
                .vectors
                .range((document, 0)..=(document, u32::MAX))
                .map(|(key, _)| key.1),
            control,
        )
    }
    fn read_vector(
        &self,
        document: DocId,
        ordinal: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<BudgetedVec<f32>>> {
        control.check()?;
        let data = self.data.read_with_control(control)?;
        let vectors = &data.vectors;
        vectors
            .get(&(document, ordinal))
            .map(|vector| copy_vector(&vector.raw_vector, control))
            .transpose()
    }
}
