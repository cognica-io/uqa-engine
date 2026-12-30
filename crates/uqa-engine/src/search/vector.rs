//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! KNN, calibrated vector, and similarity search.

use super::{storage_sql_error, Engine, SQLError, ScoredEntry};
use uqa_core::{DocId, DocSet};
use uqa_execution::serializable::vector::VectorAccess;
use uqa_storage::{read_control::StorageReadControl, StorageBackendResult, VectorIndex};

impl Engine {
    pub(super) fn vector_access(
        &self,
        table: &str,
        state: &std::sync::Arc<crate::TableState>,
        field: &str,
        index: &dyn uqa_storage::VectorIndex,
    ) -> Result<uqa_execution::serializable::vector::VectorAccess, SQLError> {
        use uqa_execution::catalog::services::CatalogSession;
        let activity = if index.is_diskann() && self.session.track_counts() {
            let name = self
                .try_resolve_query_table_name(table)
                .map_err(|error| storage_sql_error("resolve vector index owner", error))?;
            let definitions = self
                .physical_index_definitions()
                .map_err(|error| storage_sql_error("read vector index owners", error))?;
            let owner =
                name.and_then(|name| definitions.diskann_owner(&name, state.object_id(), field));
            match owner {
                Some(identity) => self.relation_observation(identity)?,
                None => None,
            }
        } else {
            None
        };
        uqa_execution::serializable::vector::VectorAccess::bind(
            self.serializable_table_state_read(state)?.as_ref(),
            &state.columns.snapshot(),
            field,
            activity,
        )
        .map_err(|error| storage_sql_error("bind vector access", error))
    }

    fn with_vector_read<R>(
        &self,
        table: &str,
        field: &str,
        read: impl FnOnce(
            &VectorAccess,
            &dyn VectorIndex,
            &StorageReadControl,
        ) -> StorageBackendResult<R>,
    ) -> Result<R, SQLError> {
        self.with_direct_table_read(table, |engine, name, state| {
            let indexes = state.vector_indexes.read();
            let index = indexes
                .get(field)
                .ok_or_else(|| SQLError::UnknownColumn(field.to_owned()))?;
            let control = engine.query_retention_control()?;
            let access = engine.vector_access(name, state, field, index)?;
            read(&access, index, &control)
                .map_err(|error| storage_sql_error("read canonical vector field", error))
        })
    }

    /// Query the full field population at the current snapshot. Each tensor ordinal
    /// counts once. An empty field has no moments.
    pub fn vector_background_moments(
        &self,
        table: &str,
        field: &str,
        query: &[f32],
    ) -> Result<Option<uqa_storage::VectorBackgroundMoments>, SQLError> {
        self.with_vector_read(table, field, |access, index, control| {
            access.background_moments(index, query, control)
        })
    }

    /// Return ordinal zero in the selected document, or `None` for an empty or absent tensor.
    pub fn get_vector(
        &self,
        table: &str,
        field: &str,
        doc_id: DocId,
    ) -> Result<Option<Vec<f32>>, SQLError> {
        self.with_vector_read(table, field, |access, index, control| {
            access
                .get_vector(index, doc_id, control)
                .map(|vector| vector.map(|value| value.into_parts().0))
        })
    }

    /// Return the document's unnormalized vectors in their stored ordinal order.
    pub fn get_document_vectors(
        &self,
        table: &str,
        field: &str,
        doc_id: DocId,
    ) -> Result<Vec<Vec<f32>>, SQLError> {
        self.with_vector_read(table, field, |access, index, control| {
            let vectors = access.document_vectors(index, doc_id, control)?;
            let (values, _memory) = vectors.into_parts();
            Ok(values
                .into_iter()
                .map(|value| value.into_parts().0)
                .collect())
        })
    }

    /// Exact cosine search restricted to a document support set, even for an approximate index.
    pub fn knn_search_filtered(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        top_k: usize,
        allowed: &DocSet,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.knn_search_filtered_by_ids(table, field, query_vector, top_k, allowed.as_slice())
    }

    /// Rank only allowed documents. IDs can repeat and need not be sorted.
    pub fn knn_search_filtered_by_ids(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        top_k: usize,
        allowed_doc_ids: impl AsRef<[DocId]>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.with_vector_read(table, field, |access, index, control| {
            let scores = access.search_documents(
                index,
                query_vector.as_ref(),
                top_k,
                allowed_doc_ids.as_ref(),
                control,
            )?;
            Ok(uqa_scoring::rank_top_k(&scores, top_k))
        })
    }

    /// Top-`k` nearest neighbors against the named vector field.
    pub(crate) fn knn_search_leaf(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        top_k: usize,
        diagnostics: Option<&uqa_execution::query::diagnostics::CapturedDiagnostics>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let Some(t) = self
            .try_query_table(table)
            .map_err(|error| storage_sql_error("resolve vector-search table", error))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let vector_indexes = t.vector_indexes.read();
        let Some(index) = vector_indexes.get(field) else {
            return Err(SQLError::UnknownColumn(field.to_string()));
        };
        let pl = self
            .vector_access(table, &t, field, index)?
            .search(
                index,
                field,
                query_vector.as_ref(),
                top_k,
                diagnostics.map(|collector| (collector, table)),
            )
            .map_err(|error| storage_sql_error("execute KNN search", error))?;
        Ok(uqa_scoring::rank_top_k(&pl, top_k))
    }

    /// Run KNN and query-pool calibration directly against the registered vector index so metadata validation does not materialize an unrelated full execution context.
    pub(crate) fn query_pool_vector_search_leaf(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        top_k: usize,
        diagnostics: Option<&uqa_execution::query::diagnostics::CapturedDiagnostics>,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        let query_vector = query_vector.as_ref();
        if query_vector.is_empty() || query_vector.iter().any(|component| !component.is_finite()) {
            return Err(SQLError::TypeMismatch(
                "calibrated vector search requires a non-empty finite query vector".to_string(),
            ));
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let Some(table_state) = self
            .try_query_table(table)
            .map_err(|error| storage_sql_error("resolve calibrated-vector table", error))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let indexes = table_state.vector_indexes.read();
        let index = indexes
            .get(field)
            .ok_or_else(|| SQLError::UnknownColumn(field.to_string()))?;
        let raw = self
            .vector_access(table, &table_state, field, index)?
            .search(
                index,
                field,
                query_vector,
                top_k,
                diagnostics.map(|collector| (collector, table)),
            )
            .map_err(|error| storage_sql_error("execute calibrated-vector KNN", error))?;
        let calibrated = uqa_operators::calibrate_query_pool_postings(
            &raw,
            uqa_operators::RelevantSampleSplit::default(),
            0.5,
        )
        .map_err(|error| storage_sql_error("calibrate vector query pool", error))?;
        Ok(uqa_scoring::rank_top_k(&calibrated, top_k))
    }

    /// Top-`k` nearest neighbors through the shared operator optimizer and
    /// executor.
    pub fn knn_search(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        top_k: usize,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.with_direct_table_read(table, |engine, name, _| {
            let tree = uqa_operators::OperatorTree::KNN {
                query_vector: query_vector.as_ref().to_vec(),
                k: top_k,
                field: field.to_string(),
            };
            let entries =
                crate::operator_tree_bridge::execute_scored_tree(engine, name, table, &[], &tree)?;
            Ok(uqa_scoring::rank_scored_entries_top_k(entries, top_k))
        })
    }

    /// Obtain the actual `DiskANN` corpus and physical-generation versions for fitting a fixed calibration model. Embedding identity remains the caller's contract. This metadata read does not execute KNN or register a serializable vector predicate.
    pub fn diskann_calibration_target(
        &self,
        table: &str,
        field: &str,
        embedding_model_id: &str,
        embedding_model_version: &str,
        candidate_k: usize,
    ) -> Result<uqa_scoring::VectorCalibrationTarget, SQLError> {
        self.with_direct_table_read(table, |engine, table_name, table| {
            let indexes = table.vector_indexes.read();
            let index = indexes
                .get(field)
                .ok_or_else(|| SQLError::UnknownColumn(field.into()))?;
            let control = engine.query_retention_control()?;
            uqa_execution::query::vector_calibration::diskann_target(
                index,
                table_name,
                field,
                (embedding_model_id, embedding_model_version),
                candidate_k,
                &control,
            )
        })
    }

    /// Apply a persisted/offline vector calibration model to a KNN pool.
    ///
    /// Unlike `calibrated_vector_match`, this path never fits parameters from the current query's top-K results. The target must match the model provenance, physical table/field, index kind, dimensions and candidate K. For `DiskANN`, obtain actual corpus/generation versions with [`Self::diskann_calibration_target`]; execution revalidates them against the same retained index used for KNN. Embedding identity and other index methods' version labels remain explicit caller contracts.
    pub fn calibrated_vector_search_with_model(
        &self,
        table: &str,
        field: &str,
        query_vector: impl AsRef<[f32]>,
        model: &uqa_scoring::VectorCalibrationModel,
        target: &uqa_scoring::VectorCalibrationTarget,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.with_direct_table_read(table, |engine, table_name, table| {
            uqa_execution::query::vector_calibration::validate_names(
                model, target, table_name, field,
            )?;

            let indexes = table.vector_indexes.read();
            let index = indexes
                .get(field)
                .ok_or_else(|| SQLError::UnknownColumn(field.to_string()))?;
            let control = engine.query_retention_control()?;
            let retained = if index.is_diskann() {
                Some(index.snapshot_with_control(&control).map_err(|error| {
                    storage_sql_error("retain calibrated-vector selection", error)
                })?)
            } else {
                None
            };
            let index = retained.as_deref().unwrap_or(index);
            uqa_execution::query::vector_calibration::validate_index(index, target, &control)?;
            let captured = engine.runtime.diagnostics.capture();
            let raw = engine
                .vector_access(table_name, table, field, index)?
                .search(
                    index,
                    field,
                    query_vector.as_ref(),
                    target.candidate_k,
                    captured.as_ref().map(|collector| (collector, table_name)),
                )
                .map_err(|error| storage_sql_error("execute calibrated-vector KNN", error))?;
            model
                .calibrate_postings(&raw, target)
                .map_err(|error| SQLError::Internal(error.to_string()))
        })
    }

    /// All documents whose cosine similarity to `query_vector` is at least
    /// `threshold`.
    pub fn vector_similarity_search(
        &self,
        table: &str,
        field: &str,
        query_vector: Vec<f32>,
        threshold: f32,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.with_direct_table_read(table, |engine, name, _| {
            let tree = uqa_operators::OperatorTree::VectorSimilarity {
                query_vector,
                threshold,
                field: field.to_string(),
            };
            let mut out =
                crate::operator_tree_bridge::execute_scored_tree(engine, name, table, &[], &tree)?;
            out.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.doc_id.cmp(&b.doc_id))
            });
            Ok(out)
        })
    }
}
