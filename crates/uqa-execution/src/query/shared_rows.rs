//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Consume an ordered shared page under the document read borrow. Only
//! selected rows transfer ownership to the physical result.

use super::table_read::TableRead;
use crate::{ExecResult, PhysicalRow, ProjectedPredicate};
use uqa_core::{DocId, Value};
use uqa_sql::{
    plan::source_projection::RelationMetadataProjection, semantics::doc_id_value, SQLError,
};
use uqa_storage::{document_store::SharedRowInput, SharedDocumentRow, StorageBackendError};

pub(super) struct SharedPage<'a> {
    pub table: &'a dyn TableRead,
    pub columns: &'a [&'a str],
    pub limit: usize,
    pub prefetch: usize,
}

impl SharedPage<'_> {
    pub fn visit(
        &self,
        after: Option<DocId>,
        mut consume: impl FnMut(DocId, SharedRowInput<'_>) -> ExecResult<bool>,
        read_error: impl FnOnce(StorageBackendError) -> SQLError,
    ) -> ExecResult<Option<usize>> {
        let mut failure = None;
        let result = self.table.read_documents().visit_next_shared_rows(
            after,
            self.limit,
            self.prefetch,
            self.columns,
            &mut |id, input| match consume(id, input) {
                Ok(more) => more,
                Err(error) => {
                    failure = Some(error);
                    false
                }
            },
        );
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(result.map_err(read_error)?)
    }
}

pub(super) fn page_capacity(byte_limit: usize, largest_row: usize) -> usize {
    byte_limit
        .div_ceil(largest_row.max(1))
        .clamp(1, crate::DEFAULT_BATCH_SIZE)
}

#[inline]
pub(super) fn select(
    input: SharedRowInput<'_>,
    predicate: Option<&ProjectedPredicate>,
) -> Result<Option<SharedDocumentRow>, SQLError> {
    if let Some(predicate) = predicate {
        let (values, slots) = input.indexed_values();
        if !predicate.keep_indexed(values, slots)? {
            return Ok(None);
        }
    }
    Ok(Some(input.into_owned()))
}

pub(super) fn append_metadata(
    row: PhysicalRow,
    metadata: RelationMetadataProjection,
    id: DocId,
    score: f64,
) -> Result<PhysicalRow, SQLError> {
    if metadata.is_empty() {
        return Ok(row);
    }
    let mut values = Vec::with_capacity(
        usize::from(metadata.includes_doc_id()) + usize::from(metadata.includes_score()),
    );
    if metadata.includes_doc_id() {
        values.push(doc_id_value(id)?);
    }
    if metadata.includes_score() {
        values.push(Value::Float(score));
    }
    Ok(row.append_values(values))
}
