//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Statement-bound row access and retrieval execution for query blocks.

use std::collections::BTreeMap;
use uqa_core::{DocId, ScoredEntry, Value};
use uqa_sql::{ast::ColumnDef, SQLError, SQLParam, ScalarExpr};
use uqa_storage::document_store::Document;

/// Reads one requested row at a time from a statement's field projection.
pub type DocumentFieldReader<'a> =
    Box<dyn FnMut(DocId) -> Result<Option<Vec<Value>>, SQLError> + Send + 'a>;

pub trait QueryDocumentRead: Sync {
    fn document_ids(&self, table: &str) -> Result<Vec<DocId>, SQLError>;
    fn document(&self, table: &str, doc_id: DocId) -> Result<Option<Document>, SQLError>;
    fn document_fields(
        &self,
        table: &str,
        ids: &[DocId],
        fields: &[&str],
    ) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError>;
    /// Bind the field names once. A session can also retain the selected relation and command overlay until the scan ends.
    fn bind_document_fields<'a>(
        &'a self,
        table: &'a str,
        columns: &'a [String],
    ) -> Result<DocumentFieldReader<'a>, SQLError> {
        let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
        Ok(Box::new(move |id| {
            Ok(self.document_fields(table, &[id], &fields)?.remove(&id))
        }))
    }
    fn column_definitions(&self, table: &str) -> Result<Option<Vec<ColumnDef>>, String>;
    /// Whether a read of `table` merges changes from the command overlay that the table's storage view does not show. A read of a table for which this is false sees exactly its storage view.
    fn command_overlay_holds(&self, table: &str) -> Result<bool, SQLError>;
}

/// What the enclosing SQL block observes from its retrieval predicate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RetrievalOutput {
    CompleteScores,
    RankedScores,
    RowCount,
}

/// Retrieval planning and execution against the caller's selected relation generation.
pub trait RelationRetrieval: Sync {
    fn prepare_accelerated<'a>(
        &'a self,
        table: &'a str,
        signal_table: &'a str,
        predicate: Option<&ScalarExpr>,
        params: &'a [SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<crate::query::scored_input::ScoredEntriesProducer<'a>>, SQLError>;
    fn optimized(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
    ) -> Result<Option<Vec<ScoredEntry>>, SQLError>;
    fn captured(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
    ) -> Result<Option<crate::query::scored_input::ProducedScoredEntries>, SQLError> {
        self.optimized(table, predicate, params)
            .map(|entries| entries.map(Into::into))
    }
    fn function(
        &self,
        table: &str,
        signal_table: &str,
        name: &str,
        args: &[ScalarExpr],
        params: &[SQLParam],
        top_k: Option<usize>,
    ) -> Result<Vec<ScoredEntry>, SQLError>;
}
