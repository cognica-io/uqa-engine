//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind physical filter leaves to the shared query index reconciliation.

use super::context::RetrievalRelations;
use crate::catalog::index::value::FieldPredicate;
use uqa_core::{
    CancellationToken, DocId, Payload, PostingEntry, PostingList, Predicate, ScoredEntry,
};
use uqa_sql::SQLError;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Candidates<'a> {
    /// The filter's source promises documents in the selected relation.
    Documents(&'a [DocId]),
    /// Other intersection operands can carry graph identities outside that relation.
    Intersection(&'a [DocId]),
}

pub(super) fn evaluate(
    relations: &dyn RetrievalRelations,
    table: &str,
    field: &str,
    predicate: &Predicate,
    candidates: Candidates<'_>,
    check_cancelled: impl Fn() -> Result<(), SQLError>,
) -> Result<PostingList, SQLError> {
    check_cancelled()?;
    let (ids, require_documents) = match candidates {
        Candidates::Documents(ids) => (ids, true),
        Candidates::Intersection(ids) => (ids, false),
    };
    let values = relations.get_document_fields(table, ids, field)?;
    let predicate = FieldPredicate {
        predicate,
        catalog: relations.field_value_catalog(),
    };
    let mut entries = Vec::with_capacity(ids.len());
    for &doc_id in ids {
        check_cancelled()?;
        let Some(value) = values.get(&doc_id) else {
            if require_documents {
                return Err(missing_document(table, doc_id));
            }
            // A standalone relational filter has no posting for an absent row.
            // Restricting its work to another operand's support must preserve that absence.
            continue;
        };
        if predicate.matches(Some(value))? {
            entries.push(PostingEntry::new(doc_id, Payload::default()));
        }
    }
    entries.sort_by_key(|entry| entry.doc_id);
    Ok(PostingList::from_sorted_unchecked(entries))
}

pub(super) fn capture(
    relations: &(impl RetrievalRelations + ?Sized),
    table: &str,
    field: &str,
    predicate: &Predicate,
    candidates: &crate::query::SelectedIds,
    bytes: usize,
    cancellation: &CancellationToken,
) -> Result<crate::query::scored_input::CapturedScoredEntries, SQLError> {
    let mut output =
        crate::query::scored_input::ScoredEntryCapture::new(bytes, cancellation.clone())?;
    let mut failure = None;
    let predicate = FieldPredicate {
        predicate,
        catalog: relations.field_value_catalog(),
    };
    for id in candidates.cursor() {
        cancellation.check()?;
        uqa_sql::expr::check_statement_cancellation()?;
        let id = id?;
        // A projected value can be arbitrarily wide. Retain one value instead of a row-count-only batch or the complete population.
        let values = relations.get_document_fields(table, &[id], field)?;
        if failure.is_some() {
            continue;
        }
        let result = values
            .get(&id)
            .ok_or_else(|| missing_document(table, id))
            .and_then(|value| predicate.matches(Some(value)));
        match result {
            Ok(true) => {
                output.push(ScoredEntry {
                    doc_id: id,
                    score: 0.0,
                })?;
            }
            Ok(false) => {}
            Err(error) => failure = Some(error),
        }
    }
    // The ordinary filter reads all projected fields before checking candidates.
    if let Some(error) = failure {
        return Err(error);
    }
    output.finish()
}

fn missing_document(table: &str, doc_id: DocId) -> SQLError {
    SQLError::Internal(format!(
        "Filter consistency error: candidate {doc_id} is missing from the document-field snapshot for table `{table}`"
    ))
}

impl super::PhysicalRetrievalDriver<'_> {
    pub(super) fn value_index_scan(
        &self,
        field: &str,
        predicate: &Predicate,
    ) -> Result<Option<PostingList>, SQLError> {
        crate::query::indexed_filter::scan(
            self.context.indexes,
            self.table,
            field,
            predicate,
            &self.context.runtime.cancellation_token(),
        )
    }
}

#[cfg(test)]
mod tests;
