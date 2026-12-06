//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Public text search and calibration reporting.

use super::{
    CalibrationMetrics, CalibrationReport, DocId, Engine, Instant, OperatorTree, SQLError,
    ScoredEntry, ScoringMode, TextScoringMode, TextSearchProfile,
};

impl Engine {
    /// Run a text query through the shared operator optimizer and executor.
    pub fn search(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        top_k: usize,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        let scoring = match mode {
            ScoringMode::BM25(params) => TextScoringMode::CustomBM25(*params),
            ScoringMode::BayesianBM25(params) => TextScoringMode::CustomBayesianBM25(*params),
        };
        self.search_bound(table, field, query, scoring, top_k)
    }

    /// Fit the selected lexical model and rank its hits in one statement snapshot.
    pub fn search_with_scoring_mode(
        &self,
        table: &str,
        field: &str,
        query: &str,
        scoring: uqa_sql::retrieval::TextScoringMode,
        top_k: usize,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        let scoring = uqa_execution::operator_tree::instantiate::bind_text_scoring(scoring);
        self.search_bound(table, field, query, scoring, top_k)
    }

    fn search_bound(
        &self,
        table: &str,
        field: &str,
        query: &str,
        scoring: TextScoringMode,
        top_k: usize,
    ) -> Result<Vec<ScoredEntry>, SQLError> {
        self.with_direct_table_read(table, |engine, name, _| {
            let tree = engine.plan_text_top_k_tree(name, field, query, scoring, top_k)?;
            let entries =
                crate::operator_tree_bridge::execute_scored_tree(engine, name, table, &[], &tree)?;
            Ok(uqa_scoring::rank_scored_entries_top_k(entries, top_k))
        })
    }

    /// Run the same planner-selected physical text path as [`Self::search`]
    /// while returning exact candidate/skip counters for benchmarks and
    /// production diagnostics.
    pub fn search_profiled(
        &self,
        table: &str,
        field: &str,
        query: &str,
        mode: &ScoringMode,
        top_k: usize,
    ) -> Result<TextSearchProfile, SQLError> {
        let started = Instant::now();
        let mut profile = self.with_direct_table_read(table, |engine, name, _| {
            let scoring = match mode {
                ScoringMode::BM25(params) => TextScoringMode::CustomBM25(*params),
                ScoringMode::BayesianBM25(params) => TextScoringMode::CustomBayesianBM25(*params),
            };
            let tree = engine.plan_text_top_k_tree(name, field, query, scoring, top_k)?;
            let physical_top_k = match tree {
                OperatorTree::Term { top_k, .. } => top_k,
                _ => None,
            };
            engine.search_leaf_profiled(name, field, query, mode, top_k, physical_top_k)
        })?;
        profile.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(profile)
    }

    /// Compute calibration diagnostics for a Bayesian BM25 query
    /// against every document in `table`, aligned to `labels` in
    /// ascending document-id order.
    pub fn calibration_report(
        &self,
        table: &str,
        field: &str,
        query: &str,
        labels: &[u8],
    ) -> Result<CalibrationReport, SQLError> {
        self.calibration_report_with_count(table, field, query, labels, None)
    }

    /// Evaluate the same query model used by search, including all zero-score documents.
    pub fn calibration_report_with_count(
        &self,
        table: &str,
        field: &str,
        query: &str,
        labels: &[u8],
        expected_relevant: Option<f64>,
    ) -> Result<CalibrationReport, SQLError> {
        self.with_direct_table_read(table, |engine, name, _| {
            engine.calibration_report_in_transaction(
                name,
                table,
                field,
                query,
                labels,
                expected_relevant,
            )
        })
    }

    fn calibration_report_in_transaction(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
        labels: &[u8],
        expected_relevant: Option<f64>,
    ) -> Result<CalibrationReport, SQLError> {
        let doc_ids = self.calibration_doc_ids(table)?;
        if labels.len() != doc_ids.len() {
            return Err(SQLError::TypeMismatch(format!(
                "labels length ({}) must match document count ({})",
                labels.len(),
                doc_ids.len()
            )));
        }
        if labels.iter().any(|label| *label > 1) {
            return Err(SQLError::TypeMismatch(
                "labels must contain only 0 or 1".into(),
            ));
        }

        let params =
            self.query_bm25_params(table, signal_table, field, query, expected_relevant)?;
        let non_match_probability = params.calibrate_raw_value(0.0);
        let mode = ScoringMode::BayesianBM25(params);
        let score_map: std::collections::BTreeMap<DocId, f64> = self
            .search(table, field, query, &mode, usize::MAX)?
            .into_iter()
            .map(|entry| (entry.doc_id, entry.score))
            .collect();
        let probabilities: Vec<f64> = doc_ids
            .iter()
            .map(|doc_id| {
                score_map
                    .get(doc_id)
                    .copied()
                    .unwrap_or(non_match_probability)
            })
            .collect();
        CalibrationMetrics::report(&probabilities, labels, 10)
            .map_err(|error| SQLError::Internal(format!("compute calibration report: {error}")))
    }
}
