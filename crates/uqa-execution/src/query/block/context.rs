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
    RankedScores(usize),
    Membership,
    /// Consume all candidate identities before visiting the selected heap rows.
    Bitmap,
}

impl RetrievalOutput {
    pub(crate) fn top_k(self) -> Option<usize> {
        match self {
            Self::RankedScores(k) => Some(k),
            _ => None,
        }
    }

    pub(super) fn exhaustive(self) -> Self {
        match self {
            Self::RankedScores(_) => Self::CompleteScores,
            output => output,
        }
    }
}

/// An ordinary table wildcard omits metadata. Correlated inputs and bound
/// internal slots can still observe a retrieval score.
pub(super) fn observes_score(
    expression: &ScalarExpr,
    subqueries: &[uqa_sql::plan::QueryPlan],
    stored_score: bool,
) -> bool {
    use uqa_sql::{
        registry::{lookup, FunctionKind},
        semantics::{META_QUALIFIER, META_SCORE_COLUMN, SCORE_COLUMN},
    };
    let mut observes = false;
    let mut observe = |node: &ScalarExpr| {
        observes |= match node {
            ScalarExpr::Column(column) => !stored_score && column == SCORE_COLUMN,
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                (qualifier == META_QUALIFIER && column == META_SCORE_COLUMN)
                    || (!stored_score && column == SCORE_COLUMN)
            }
            ScalarExpr::QualifiedStar(qualifier) => qualifier == META_QUALIFIER,
            ScalarExpr::InternalColumn(_) => true,
            ScalarExpr::Func { name, .. } => matches!(
                lookup(name),
                Some(FunctionKind::ScoreBM25 | FunctionKind::ScoreBayesianBM25)
            ),
            _ => false,
        }
    };
    if expression.contains_subquery() {
        let mut references =
            uqa_sql::binding::scoped_references::ScopedReferences::new(&mut observe);
        references.expression(expression, subqueries);
        if !references.is_complete() {
            return true;
        }
    } else {
        uqa_sql::semantics::visit_input_values(expression, &mut observe);
    }
    observes
}

/// Retrieval planning and execution against the caller's selected relation generation.
pub trait RelationRetrieval: Sync {
    /// Select the same physical tree as a prepared read, without opening a producer.
    fn plan_accelerated(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<crate::operator_tree::query::AcceleratedAccess>, SQLError>;
    fn accelerated_entries<'a>(
        &'a self,
        table: &'a str,
        signal_table: &'a str,
        tree: uqa_operators::OperatorTree,
        params: &'a [SQLParam],
        output: RetrievalOutput,
    ) -> crate::query::scored_input::ScoredEntriesProducer<'a>;
    fn optimized(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<Vec<ScoredEntry>>, SQLError>;
    fn captured(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<crate::query::scored_input::ProducedScoredEntries>, SQLError> {
        self.optimized(table, predicate, params, output)
            .map(|entries| entries.map(Into::into))
    }
    fn function(
        &self,
        table: &str,
        signal_table: &str,
        name: &str,
        args: &[ScalarExpr],
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Vec<ScoredEntry>, SQLError>;
}
