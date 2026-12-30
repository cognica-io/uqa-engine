//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The summary is a sibling of canonical ordinals, so a vector scan never
//! encounters a metadata row. Both are evaluated against one mutation view.

use super::{read::CanonicalDecoder, KeyValueVectorIndex};
use crate::{
    key_value::{codec, KeyValueBatch, KeyValueRead},
    mvcc::{RecordDeltaLayout, VersionError, VersionResult},
    read_control::StorageReadControl,
    vector_index::SharedUnitSum,
    StorageBackendResult,
};
use uqa_core::memory::BudgetedVec;

pub(in crate::key_value) const ROOT: &[u8] = b"\0uqa-vector-sum-v1\0";

pub(in crate::key_value) fn table_prefix(table: &str) -> StorageBackendResult<Vec<u8>> {
    Ok(codec::namespaced(ROOT, &codec::vector_key_prefix(table)?))
}

pub(in crate::key_value) fn key(table: &str, field: &str) -> StorageBackendResult<Vec<u8>> {
    Ok(address(&codec::vector_field_prefix(table, field)?))
}

pub(super) fn address(vectors: &[u8]) -> Vec<u8> {
    codec::namespaced(ROOT, vectors)
}

pub struct VectorSums;

impl RecordDeltaLayout<SharedUnitSum> for VectorSums {
    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<SharedUnitSum> {
        let field = key.strip_prefix(ROOT).ok_or(VersionError::InvalidEncoding(
            "invalid vector sum namespace",
        ))?;
        if codec::vector_address_len(field)? != field.len() {
            return Err(VersionError::InvalidEncoding("invalid vector sum address"));
        }
        SharedUnitSum::decode(value, control)
    }
    fn encode(
        &self,
        _key: &[u8],
        _template: &[u8],
        state: &SharedUnitSum,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        state.encode(control)
    }
}

pub(in crate::key_value) fn read_sum(
    read: &dyn KeyValueRead,
    key: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<SharedUnitSum> {
    control.check()?;
    let mut sum = None;
    read.visit_value(key, &mut |value| {
        sum = Some(
            value
                .map(|bytes| SharedUnitSum::decode(bytes, control))
                .transpose()
                .map_err(VersionError::into_storage_error)?
                .unwrap_or_default(),
        );
        Ok(())
    })?;
    sum.ok_or_else(|| {
        VersionError::InvalidEncoding("vector summary read omitted its value").into_storage_error()
    })
}

impl KeyValueVectorIndex {
    pub(in crate::key_value) fn migrate_summary(&self) -> StorageBackendResult<()> {
        use crate::key_value::{index_view::evaluate_mutation, ivf_persistence};
        evaluate_mutation(self.store.as_ref(), |read, batch| {
            let control = read.control();
            let sum = if let Some(sum) = ivf_persistence::migrate_cells(
                read,
                batch,
                self,
                &self.table,
                &self.field,
                self.dimensions,
            )? {
                sum
            } else {
                let mut sum = SharedUnitSum::default();
                self.visit_canonical_from(read, |_, _, vector| {
                    sum.edit(self.dimensions, control.memory())?.insert(vector);
                    Ok(())
                })?;
                sum
            };
            if sum.dimensions() != 0 {
                let payload = sum
                    .encode(control)
                    .map_err(VersionError::into_storage_error)?;
                batch.put(&key(&self.table, &self.field)?, &payload)?;
            }
            Ok(())
        })
    }

    pub(super) fn stage_sum(
        &self,
        read: &dyn KeyValueRead,
        batch: &mut dyn KeyValueBatch,
        doc_id: u64,
        vectors: &[Vec<f32>],
    ) -> StorageBackendResult<()> {
        let control = read.control();
        let key = key(&self.table, &self.field)?;
        let mut sum = read_sum(read, &key, control)?;
        let mut decoder = CanonicalDecoder::new(self);
        let mut changed = false;
        read.visit_prefix(
            &codec::vector_doc_prefix(&self.table, &self.field, doc_id)?,
            &mut |address, bytes| {
                control.check()?;
                let _payload = control.memory().reserve(bytes.len())?;
                let (_, _, vector) = decoder.decode(address, bytes)?;
                sum.edit(self.dimensions, control.memory())?
                    .remove_stored(&vector)?;
                changed = true;
                Ok(())
            },
        )?;
        for vector in vectors {
            control.check()?;
            sum.edit(self.dimensions, control.memory())?.insert(vector);
            changed = true;
        }
        if changed {
            let data = sum
                .encode(control)
                .map_err(VersionError::into_storage_error)?;
            drop(sum);
            batch.replace_vector_sum(&key, &data)?;
        }
        Ok(())
    }
}
