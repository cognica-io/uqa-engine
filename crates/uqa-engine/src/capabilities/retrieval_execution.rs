//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind retrieval leaves to the active statement state.

use crate::{Engine, ScoringMode};
use uqa_core::{DocId, ScoredEntry};
use uqa_execution::query::block::context::RetrievalOutput;
use uqa_execution::query::retrieval::context::{
    RetrievalDocuments, TextRetrieval, VectorPoolRetrieval,
};
use uqa_scoring::BayesianBM25Params;
use uqa_sql::{SQLError, SQLParam, ScalarExpr};
use uqa_storage::document_store::Document;

impl TextRetrieval for Engine {
    fn query_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.query_bm25_params(table, signal_table, field, query, None)
    }
    fn search(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        top_k: usize,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.search_leaf(table, field, query, mode, top_k, None)
    }
}

impl RetrievalDocuments for Engine {
    fn get_document(&self, table: &str, doc_id: DocId) -> Result<Option<Document>, SQLError> {
        self.get_query_document(table, doc_id)
    }
}

impl VectorPoolRetrieval for Engine {
    fn query_pool(
        &self,
        table: &str,
        field: &str,
        query_vector: &[f32],
        k: usize,
        diagnostics: Option<&uqa_execution::query::diagnostics::CapturedDiagnostics>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.query_pool_vector_search_leaf(table, field, query_vector, k, diagnostics)
    }
}

impl Engine {
    pub(crate) fn retrieval_binding(
        &self,
    ) -> uqa_execution::operator_tree::binding::RetrievalBinding<'_> {
        uqa_execution::operator_tree::binding::RetrievalBinding {
            hook: self,
            graphs: self,
        }
    }
}

impl Engine {
    pub(crate) fn retrieval_query_context(
        &self,
    ) -> uqa_execution::operator_tree::query::RetrievalQueryContext<'_> {
        uqa_execution::operator_tree::query::RetrievalQueryContext {
            binding: self.retrieval_binding(),
            trees: self.tree_execution_context(),
            planner: self,
            graphs: self,
        }
    }
}

impl uqa_execution::query::block::context::RelationRetrieval for Engine {
    fn plan_accelerated(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<uqa_operators::OperatorTree>, SQLError> {
        self.retrieval_query_context()
            .plan_accelerated(table, predicate, params, output)
    }
    fn prepare_accelerated<'a>(
        &'a self,
        table: &'a str,
        signal_table: &'a str,
        predicate: Option<&ScalarExpr>,
        params: &'a [SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<uqa_execution::query::scored_input::ScoredEntriesProducer<'a>>, SQLError>
    {
        self.retrieval_query_context().prepare_accelerated(
            table,
            signal_table,
            predicate,
            params,
            output,
        )
    }
    fn optimized(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<Vec<ScoredEntry>>, SQLError> {
        self.retrieval_query_context()
            .optimized(table, predicate, params, output)
    }
    fn captured(
        &self,
        table: &str,
        predicate: Option<&ScalarExpr>,
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Option<uqa_execution::query::scored_input::ProducedScoredEntries>, SQLError> {
        self.retrieval_query_context()
            .captured(table, predicate, params, output)
    }
    fn function(
        &self,
        table: &str,
        signal_table: &str,
        name: &str,
        args: &[ScalarExpr],
        params: &[SQLParam],
        output: RetrievalOutput,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.retrieval_query_context()
            .function(table, signal_table, name, args, params, output)
    }
}
