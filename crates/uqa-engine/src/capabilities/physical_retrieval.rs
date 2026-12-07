//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind physical retrieval to retained table generations and active statement state.

use crate::{Engine, ScoringMode, TableState};
use std::{collections::BTreeMap, sync::Arc};
use uqa_core::{DocId, ScoredEntry, Value};
use uqa_execution::operator_tree::driver::{
    context::{
        PhysicalDriverContext, PhysicalTextRetrieval, PhysicalVectorRetrieval, RetrievalGraphs,
        RetrievalIndexState, RetrievalIndexes, RetrievalModels, RetrievalRelations,
        RetrievalSnapshots, TextIndexRead, VectorIndexRead,
    },
    PhysicalRetrievalDriver,
};
use uqa_operators::{base::ExecutionContext, TextTopKPlan};
use uqa_scoring::BayesianBM25Params;
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::{
    ast::{ColumnDef, ColumnType},
    SQLError, SQLParam,
};
use uqa_storage::{document_store::Document, CatalogIndexRow, DocumentStore, StorageBackendResult};

struct TableIndexState(Arc<TableState>);
impl RetrievalIndexState for TableIndexState {
    fn columns(&self) -> SharedTableDefinition<Vec<ColumnDef>> {
        self.0.columns.snapshot()
    }
    fn inverted_index(&self) -> TextIndexRead<'_> {
        Box::new(self.0.inverted_index.read())
    }
    fn vector_indexes(&self) -> VectorIndexRead<'_> {
        Box::new(self.0.vector_indexes.read())
    }
}

impl RetrievalRelations for Engine {
    fn field_value_catalog(&self) -> Option<&dyn uqa_sql::expr::SQLValueCatalog> {
        Some(self)
    }

    fn serializable_read(
        &self,
        table: &str,
    ) -> Result<Option<uqa_execution::serializable::SerializableRelationRead>, SQLError> {
        self.serializable_table_read(table)
    }

    fn try_describe_query_table(
        &self,
        table: &str,
    ) -> StorageBackendResult<Option<Vec<ColumnDef>>> {
        self.try_describe_query_table(table)
    }
    fn has_table(&self, table: &str) -> StorageBackendResult<bool> {
        self.has_table_in_execution(table)
    }
    fn column_type(&self, table: &str, field: &str) -> StorageBackendResult<Option<ColumnType>> {
        self.column_type(table, field)
    }
    fn table_doc_ids(&self, table: &str) -> Result<Vec<DocId>, SQLError> {
        self.query_table_doc_ids(table)
    }
    fn table_doc_id_page(
        &self,
        table: &str,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_core::memory::BudgetedVec<DocId>, SQLError> {
        uqa_execution::mutation::constraints::context::MutationRead::table_doc_id_page(
            self, table, after, limit, control,
        )
    }
    fn get_document_fields(
        &self,
        table: &str,
        ids: &[DocId],
        field: &str,
    ) -> Result<BTreeMap<DocId, Value>, SQLError> {
        self.get_document_fields(table, ids, field)
    }
    fn capture_document_filter(
        &self,
        table: &str,
        ids: &uqa_execution::query::SelectedIds,
        field: &str,
        predicate: &uqa_core::Predicate,
        bytes: usize,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<uqa_execution::query::scored_input::CapturedScoredEntries, SQLError> {
        let state = self.require_query_table(table)?;
        let columns = state.columns.snapshot();
        let changes = self.command_overlay_changes(table)?;
        let documents = state.document_store.read();
        uqa_execution::query::document_projection::FilterProjection {
            source: documents.as_ref(),
            changes: changes.as_ref(),
            definitions: &columns,
        }
        .capture_bound_projection(
            table,
            ids,
            field,
            uqa_execution::catalog::index::value::FieldPredicate {
                predicate,
                catalog: Some(self),
            },
            bytes,
            (
                cancellation,
                uqa_execution::query::document_projection::TupleHeaders::Live(
                    &*state,
                    &self.query_retention_control()?,
                ),
            ),
        )
    }
}

impl RetrievalSnapshots for Engine {
    fn snapshot_context(&self, table: &str) -> Result<Option<ExecutionContext>, SQLError> {
        self.snapshot_context(table)
    }
    fn snapshot_context_for_scores(
        &self,
        table: &str,
    ) -> Result<Option<ExecutionContext>, SQLError> {
        self.snapshot_context_for_scores(table)
    }
    fn snapshot_context_with_document_store(
        &self,
        table: &str,
        documents: Arc<dyn DocumentStore>,
    ) -> Result<Option<ExecutionContext>, SQLError> {
        self.snapshot_context_with_document_store(table, documents)
    }
    fn get_documents_with_materialized_projection(
        &self,
        table: &str,
        ids: &[DocId],
        projection: &[String],
    ) -> Result<BTreeMap<DocId, Document>, SQLError> {
        self.get_documents_with_materialized_projection(table, ids, projection)
    }
}

impl RetrievalIndexes for Engine {
    fn query_table_indexes(
        &self,
        table: &str,
    ) -> StorageBackendResult<Option<Box<dyn RetrievalIndexState>>> {
        Ok(self
            .try_query_table(table)?
            .map(|state| Box::new(TableIndexState(state)) as Box<dyn RetrievalIndexState>))
    }
    fn table_indexes(
        &self,
        table: &str,
    ) -> StorageBackendResult<Option<Box<dyn RetrievalIndexState>>> {
        Ok(self
            .table(table)?
            .map(|state| Box::new(TableIndexState(state)) as Box<dyn RetrievalIndexState>))
    }
    fn catalog_index(&self, name: &str) -> StorageBackendResult<Option<CatalogIndexRow>> {
        self.catalog_index_in_execution(name)
    }
    fn resolve_table_name(&self, table: &str) -> StorageBackendResult<Option<String>> {
        self.resolve_table_name(table)
    }
}

impl PhysicalTextRetrieval for Engine {
    fn query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
        count: Option<f64>,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.query_bm25_params(table, signal_table, field, query, count)
    }
    fn explicit_bm25_params(
        &self,
        signal_table: &str,
        field: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        self.explicit_bm25_params(signal_table, field)
    }
    fn explicit_query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        self.explicit_query_bm25_params(table, signal_table, field, query)
    }
    fn calibration_population(&self, table: &str) -> Result<u64, SQLError> {
        self.observe_calibration_population(table)?;
        self.table_doc_count(table)
    }
    fn validate_text_search_field(&self, table: &str, field: &str) -> Result<(), SQLError> {
        self.validate_text_search_field(table, field)
    }
    fn fts_fields_for_table(&self, table: &str) -> Result<Vec<String>, SQLError> {
        self.fts_fields_for_table(table)
    }
    fn search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        limit: usize,
        top_k: Option<TextTopKPlan>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.search_leaf(table, field, query, mode, limit, top_k)
    }

    fn visit_search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        visitor: &mut dyn FnMut(ScoredEntry) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.visit_search_leaf(table, field, query, mode, visitor)
    }
}

impl PhysicalVectorRetrieval for Engine {
    fn knn_search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &[f32],
        k: usize,
        diagnostics: Option<&uqa_execution::query::diagnostics::CapturedDiagnostics>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.knn_search_leaf(table, field, query, k, diagnostics)
    }
}

impl RetrievalGraphs for Engine {
    fn graph_handle(
        &self,
        graph: &str,
    ) -> Result<Option<Arc<uqa_graph::GraphStoreHandle>>, SQLError> {
        self.graph_handle_in_execution(graph).map_err(|error| {
            uqa_execution::storage_errors::storage_error("retain graph reader", &error)
        })
    }
}

impl RetrievalModels for Engine {
    fn load_model(&self, name: &str) -> Result<Option<uqa_ml::DeepModel>, SQLError> {
        self.load_model_in_execution(name)
    }
}

impl Engine {
    pub(crate) fn physical_driver_context(&self) -> PhysicalDriverContext<'_> {
        PhysicalDriverContext {
            runtime: self.query_runtime_view(),
            parallel: &self.extensions.parallel,
            relations: self,
            snapshots: self,
            indexes: self,
            text: self,
            vector: self,
            graphs: self,
            models: self,
            text_catalog: self,
            text_functions: self,
            documents: self,
            vector_pool: self,
            functions: self,
        }
    }
    pub(crate) fn physical_retrieval_driver<'a>(
        &'a self,
        table: &'a str,
        signal_table: &'a str,
        params: &'a [SQLParam],
    ) -> PhysicalRetrievalDriver<'a> {
        PhysicalRetrievalDriver::new(self.physical_driver_context(), table, signal_table, params)
    }
    pub(crate) fn tree_execution_context(
        &self,
    ) -> uqa_execution::operator_tree::runtime::TreeExecutionContext<'_> {
        uqa_execution::operator_tree::runtime::TreeExecutionContext {
            driver: self.physical_driver_context(),
            optimizer: self,
            transaction: self,
        }
    }
}

impl uqa_execution::operator_tree::runtime::RetrievalPlanOptimizer for Engine {
    fn optimize(
        &self,
        table: &str,
        tree: &uqa_operators::OperatorTree,
    ) -> Result<uqa_operators::OperatorTree, SQLError> {
        Ok(
            uqa_planner::retrieval_planning::query_optimizer(self, table, tree)?
                .optimize(tree.clone()),
        )
    }
}
impl uqa_execution::operator_tree::runtime::RetrievalTransactionState for Engine {
    fn transaction_depth(&self) -> usize {
        self.transaction_depth()
    }

    fn has_statement_read_view(&self) -> bool {
        uqa_execution::statement::batch::context::BatchTransactions::has_retained_read_snapshot(
            self,
        ) || self.transaction_depth() != 0
    }
}
