//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog, snapshot and leaf inputs for physical retrieval execution.

use crate::query::retrieval::context::{RetrievalDocuments, TextRetrieval, VectorPoolRetrieval};
use std::{collections::BTreeMap, ops::Deref, sync::Arc};
use uqa_core::{DocId, ScoredEntry, Value};
use uqa_graph::GraphStoreHandle;
use uqa_operators::{base::ExecutionContext, TextTopKPlan};
use uqa_scoring::{BayesianBM25Params, ScoringMode};
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::{
    ast::{ColumnDef, ColumnType},
    expr::EngineHook,
    semantics::text_indexes::TextMatchCatalog,
    SQLError,
};
use uqa_storage::{
    document_store::Document, CatalogIndexRow, DocumentStore, InvertedIndex, StorageBackendResult,
};

pub type TextIndexRead<'a> =
    Box<dyn Deref<Target = uqa_storage::StorageHandle<dyn InvertedIndex>> + 'a>;
pub type VectorIndexRead<'a> =
    Box<dyn Deref<Target = uqa_storage::vector_index::VectorIndexes> + 'a>;

pub trait RetrievalIndexState: Send + Sync {
    fn columns(&self) -> SharedTableDefinition<Vec<ColumnDef>>;
    fn inverted_index(&self) -> TextIndexRead<'_>;
    fn vector_indexes(&self) -> VectorIndexRead<'_>;
}

pub trait RetrievalRelations: Sync {
    /// Type descriptors visible to predicates on the selected relation.
    fn field_value_catalog(&self) -> Option<&dyn uqa_sql::expr::SQLValueCatalog> {
        None
    }

    fn serializable_read(
        &self,
        table: &str,
    ) -> Result<Option<crate::serializable::SerializableRelationRead>, SQLError>;

    fn try_describe_query_table(&self, table: &str)
        -> StorageBackendResult<Option<Vec<ColumnDef>>>;
    fn has_table(&self, table: &str) -> StorageBackendResult<bool>;
    fn column_type(&self, table: &str, field: &str) -> StorageBackendResult<Option<ColumnType>>;
    fn table_doc_ids(&self, table: &str) -> Result<Vec<DocId>, SQLError>;
    fn table_doc_id_page(
        &self,
        table: &str,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_core::memory::BudgetedVec<DocId>, SQLError>;
    fn get_document_fields(
        &self,
        table: &str,
        ids: &[DocId],
        field: &str,
    ) -> Result<BTreeMap<DocId, Value>, SQLError>;
    /// Retain the selected projection context and its original read/evaluation ordering while capturing complete filter support.
    fn capture_document_filter(
        &self,
        table: &str,
        ids: &crate::query::SelectedIds,
        field: &str,
        predicate: &uqa_core::Predicate,
        bytes: usize,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<crate::query::scored_input::CapturedScoredEntries, SQLError> {
        super::filter::capture(self, table, field, predicate, ids, bytes, cancellation)
    }
}

pub trait RetrievalSnapshots: Sync {
    fn snapshot_context(&self, table: &str) -> Result<Option<ExecutionContext>, SQLError>;
    /// Retain the relation boundary for already evaluated score signals. Fusion does not read vector indexes; adapters can omit their physical snapshots.
    fn snapshot_context_for_scores(
        &self,
        table: &str,
    ) -> Result<Option<ExecutionContext>, SQLError> {
        self.snapshot_context(table)
    }
    fn snapshot_context_with_document_store(
        &self,
        table: &str,
        documents: Arc<dyn DocumentStore>,
    ) -> Result<Option<ExecutionContext>, SQLError>;
    fn get_documents_with_materialized_projection(
        &self,
        table: &str,
        ids: &[DocId],
        projection: &[String],
    ) -> Result<BTreeMap<DocId, Document>, SQLError>;
}

pub trait RetrievalIndexes: crate::query::indexed_filter::QueryIndexRead {
    fn query_table_indexes(
        &self,
        table: &str,
    ) -> StorageBackendResult<Option<Box<dyn RetrievalIndexState>>>;
    fn table_indexes(
        &self,
        table: &str,
    ) -> StorageBackendResult<Option<Box<dyn RetrievalIndexState>>>;
    fn catalog_index(&self, name: &str) -> StorageBackendResult<Option<CatalogIndexRow>>;
    fn resolve_table_name(&self, table: &str) -> StorageBackendResult<Option<String>>;
}

pub trait PhysicalTextRetrieval: Sync {
    fn query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
        count: Option<f64>,
    ) -> Result<BayesianBM25Params, SQLError>;
    fn explicit_bm25_params(
        &self,
        signal_table: &str,
        field: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError>;
    fn explicit_query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError>;
    fn calibration_population(&self, table: &str) -> Result<u64, SQLError>;
    fn validate_text_search_field(&self, table: &str, field: &str) -> Result<(), SQLError>;
    fn fts_fields_for_table(&self, table: &str) -> Result<Vec<String>, SQLError>;
    fn search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        limit: usize,
        top_k: Option<TextTopKPlan>,
    ) -> Result<Vec<ScoredEntry>, SQLError>;
    fn visit_search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        visitor: &mut dyn FnMut(ScoredEntry) -> Result<(), SQLError>,
    ) -> Result<(), SQLError>;
}

pub trait PhysicalVectorRetrieval: Sync {
    fn knn_search_leaf(
        &self,
        table: &str,
        field: &str,
        query: &[f32],
        k: usize,
        diagnostics: Option<&crate::query::diagnostics::CapturedDiagnostics>,
    ) -> Result<Vec<ScoredEntry>, SQLError>;
}

pub trait RetrievalGraphs: Sync {
    fn graph_handle(&self, graph: &str) -> Result<Option<Arc<GraphStoreHandle>>, SQLError>;
}

pub trait RetrievalModels: Sync {
    fn load_model(&self, name: &str) -> Result<Option<uqa_ml::DeepModel>, SQLError>;
}

#[derive(Clone, Copy)]
pub struct PhysicalDriverContext<'a> {
    pub runtime: crate::query::runtime::QueryRuntimeView<'a>,
    pub parallel: &'a crate::parallel::ParallelExecutor,
    pub relations: &'a dyn RetrievalRelations,
    pub snapshots: &'a dyn RetrievalSnapshots,
    pub indexes: &'a dyn RetrievalIndexes,
    pub text: &'a dyn PhysicalTextRetrieval,
    pub vector: &'a dyn PhysicalVectorRetrieval,
    pub graphs: &'a dyn RetrievalGraphs,
    pub models: &'a dyn RetrievalModels,
    pub text_catalog: &'a (dyn TextMatchCatalog + Sync),
    pub text_functions: &'a (dyn TextRetrieval + Sync),
    pub documents: &'a (dyn RetrievalDocuments + Sync),
    pub vector_pool: &'a (dyn VectorPoolRetrieval + Sync),
    pub functions: &'a (dyn EngineHook + Sync),
}
