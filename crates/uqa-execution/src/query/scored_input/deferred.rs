//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Defer scored row production until the consumer requests rows.

use super::{
    ProducedScoredEntries, RecheckDoc, ScoredDocumentSource, ScoredEntriesProducer, ScoredInput,
};
use crate::query::deferred::DeferredOperator;
use crate::{PhysicalOperator, RowSource, TableScan};
use std::sync::Arc;
use uqa_sql::SQLError;

use super::ScoredInputCursor;
use crate::query::document_changes::DocumentChanges;

pub(in crate::query) enum DeferredOrder {
    Retrieval(Option<usize>),
    Heap(Option<DocumentChanges>),
}

impl ScoredDocumentSource {
    /// Only relational membership has heap order. Search operators retain
    /// every score bit and their complete production order through spill.
    fn order_membership(mut self, changes: Option<&DocumentChanges>) -> Result<Self, SQLError> {
        let table = self.table.as_ref();
        let bytes = self.scan_batch_bytes;
        let cancellation = self.index_read_control.cancellation();
        let ordered = match &mut self.input {
            ScoredInputCursor::Captured(entries) if entries.estimated_cardinality() > 1 => {
                crate::query::SelectedIds::heap_selection(
                    table,
                    changes,
                    bytes,
                    cancellation,
                    entries.access.tuple_scan(),
                    entries.ascending,
                    entries.by_ref().map(|entry| entry.map(|row| row.doc_id)),
                )?
            }
            ScoredInputCursor::Entries(entries) if entries.len() > 1 => {
                let ascending = entries.as_slice().is_sorted_by_key(|row| row.doc_id);
                crate::query::SelectedIds::heap_selection(
                    table,
                    changes,
                    bytes,
                    cancellation,
                    uqa_storage::document_store::TupleScan::Heap,
                    ascending,
                    entries.by_ref().map(|entry| Ok(entry.doc_id)),
                )?
            }
            _ => None,
        };
        if let Some(ids) = ordered {
            self.input = ScoredInputCursor::Candidates(Box::new(ids.cursor()));
        }
        Ok(self)
    }
}

pub(in crate::query) fn defer_entries<'a>(
    source: ScoredDocumentSource,
    pending: Option<ScoredEntriesProducer<'a>>,
    order: DeferredOrder,
    pins: Option<Arc<Vec<RecheckDoc>>>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let Some(pending) = pending else {
        let mut source = source.with_recheck_pins(pins)?;
        if matches!(source.input, super::ScoredInputCursor::All { .. })
            && !source.rows_are_interchangeable()
            && !source.table.read_documents().ids_follow_tuple_order()
        {
            let schema = source
                .physical_schema()
                .cloned()
                .ok_or_else(|| SQLError::Internal("heap scan has no bound row schema".into()))?;
            return Ok(Box::new(DeferredOperator::from_rows(
                schema,
                Box::new(move || {
                    if let Some(ids) = crate::query::SelectedIds::heap(
                        source.table.as_ref(),
                        None,
                        source.scan_batch_bytes,
                        source.index_read_control.cancellation(),
                    )? {
                        source.serializable.observe_relation()?;
                        source.input = super::ScoredInputCursor::Candidates(Box::new(ids.cursor()));
                        source.ordering.clear();
                    }
                    Ok(Box::new(source) as Box<dyn RowSource>)
                }),
            )));
        }
        return Ok(Box::new(TableScan::new(Box::new(source))));
    };
    let schema = source
        .physical_schema()
        .cloned()
        .ok_or_else(|| SQLError::Internal("scored retrieval has no bound row schema".into()))?;
    Ok(Box::new(DeferredOperator::from_rows(
        schema,
        Box::new(move || {
            let top_k = match order {
                DeferredOrder::Retrieval(cutoff) => cutoff,
                DeferredOrder::Heap(_) => None,
            };
            let source = match pending()? {
                ProducedScoredEntries::Materialized(entries) => {
                    let mut input = ScoredInput::entries(entries, true);
                    if let Some(top_k) = top_k {
                        input.retain_top_scores_with_ties(top_k);
                    }
                    let ScoredInput::Entries { entries, .. } = input else {
                        unreachable!("explicit scored entries")
                    };
                    source.with_retrieval_entries(entries)
                }
                ProducedScoredEntries::Captured(entries, statistics) => {
                    if top_k.is_some() {
                        return Err(SQLError::Internal(
                            "complete retrieval capture cannot apply a score cutoff".into(),
                        ));
                    }
                    source.with_captured_entries(entries, statistics)
                }
            };
            let source = match order {
                DeferredOrder::Retrieval(_) => source,
                DeferredOrder::Heap(changes) => source.order_membership(changes.as_ref())?,
            };
            Ok(Box::new(source.with_recheck_pins(pins)?) as Box<dyn RowSource>)
        }),
    )))
}
