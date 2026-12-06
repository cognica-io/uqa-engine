//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bayesian BM25 parameter loading, staleness, sampling, and estimation.

use uqa_storage::InvertedIndex;

use super::{
    analyze_query_terms, storage_sql_error, BM25Params, BTreeMap, BayesianBM25Params, Engine,
    SQLError, TokenTermKey, UnsupervisedBm25ScoreEstimator,
};

/// Auto-estimated parameters are refreshed once the corpus doubles or
/// halves relative to the document count stamped at estimation time.
const ESTIMATE_STALENESS_FACTOR: f64 = 2.0;

/// A stamped legacy estimate was created implicitly unless the caller selected the field model.
pub(super) const USE_FIELD_MODEL: &str = "use_field_model";

fn is_explicit_model(params: &BTreeMap<String, f64>) -> bool {
    !params.contains_key("estimated_doc_count") || params.get(USE_FIELD_MODEL) == Some(&1.0)
}

pub(super) fn resolve_saved_params(params: &BTreeMap<String, f64>) -> BayesianBM25Params {
    let mut resolved = BayesianBM25Params::default();
    if let Some(alpha) = params
        .get("alpha")
        .copied()
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        resolved.alpha = alpha;
    }
    if let Some(beta) = params
        .get("beta")
        .copied()
        .filter(|value| value.is_finite())
    {
        resolved.beta = beta;
    }
    if let Some(base_rate) = params
        .get("base_rate")
        .copied()
        .filter(|value| value.is_finite() && (0.0..1.0).contains(value))
    {
        resolved.base_rate = base_rate;
    }
    if let Some(calibration_tokens) = params
        .get("calibration_tokens")
        .copied()
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        resolved.calibration_tokens = calibration_tokens;
        if let Some(beta_slope) = params
            .get("beta_slope")
            .copied()
            .filter(|value| value.is_finite())
        {
            resolved.beta_slope = beta_slope;
        }
        if let Some(sigma_slope) = params
            .get("sigma_slope")
            .copied()
            .filter(|value| value.is_finite())
        {
            resolved.sigma_slope = sigma_slope;
        }
    }
    resolved
}

impl Engine {
    pub(crate) fn observe_calibration_population(&self, table: &str) -> Result<(), SQLError> {
        if let Some(read) = self.serializable_table_read(table)? {
            read.observe_scan()?;
        }
        Ok(())
    }

    pub(super) fn calibration_doc_ids(
        &self,
        table: &str,
    ) -> Result<Vec<uqa_core::DocId>, SQLError> {
        self.observe_calibration_population(table)?;
        let mut ids = self.query_table_doc_ids(table)?;
        ids.sort_unstable();
        Ok(ids)
    }

    /// The same registry also stores arbitrary application and vector signals.
    /// Surface names that a lexical parameter set cannot bind to text retrieval.
    pub(crate) fn lexical_key_warning(
        &self,
        name: &str,
        params_json: &str,
    ) -> Result<Option<uqa_sql::SQLNotice>, SQLError> {
        let Ok(values) = serde_json::from_str::<BTreeMap<String, f64>>(params_json) else {
            return Ok(None);
        };
        if !(values.contains_key("alpha") && values.contains_key("beta")) {
            return Ok(None);
        }
        if let Some((table, field)) = name.rsplit_once('.') {
            match self.validate_text_search_field(table, field) {
                Ok(()) => return Ok(None),
                Err(
                    SQLError::UnknownTable(_)
                    | SQLError::UnknownColumn(_)
                    | SQLError::TypeMismatch(_),
                ) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(Some(uqa_sql::SQLNotice::warning(format!("saved signal {name:?} has lexical parameters but does not resolve to an indexed table.field for Bayesian BM25"))))
    }

    /// Explicit field models take precedence over the default convention.
    /// A persisted pseudo-query estimate belongs to the legacy corpus model.
    pub(crate) fn explicit_bm25_params(
        &self,
        signal_table: &str,
        field: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        let key = format!("{signal_table}.{field}");
        if let Some(model) = self.runtime.bayesian_params_cache.read().get(&key).copied() {
            return Ok(Some(model));
        }
        let Some(json) = self.load_scoring_params(&key)? else {
            return Ok(None);
        };
        let values: BTreeMap<String, f64> = serde_json::from_str(&json).map_err(|error| {
            SQLError::Internal(format!(
                "decode persisted scoring parameters `{key}`: {error}"
            ))
        })?;
        if !is_explicit_model(&values) {
            return Ok(None);
        }
        let model = resolve_saved_params(&values);
        self.runtime
            .bayesian_params_cache
            .write()
            .insert(key, model);
        Ok(Some(model))
    }

    pub(crate) fn explicit_query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        let Some(model) = self.explicit_bm25_params(signal_table, field)? else {
            return Ok(None);
        };
        if model.calibration_tokens == 0.0 {
            return Ok(Some(model));
        }
        let state = self.require_query_table(table)?;
        let index = state.inverted_index.read();
        let index = uqa_execution::serializable::text::ObservedTextIndex::new(
            index.as_ref(),
            self.serializable_table_read(table)?,
            state.columns.snapshot(),
        );
        let units = index
            .search_analyzer_revision(field)
            .and_then(|rev| Ok(rev.analyze_tokens(query)?.tokens().len()))
            .map_err(|error| storage_sql_error("analyze calibration query", error))?;
        Ok(Some(BayesianBM25Params {
            calibration_tokens: 0.0,
            ..model.scaled_for_query_terms(units)
        }))
    }

    /// Resolve the model used by Bayesian retrieval for this query and snapshot.
    /// An explicit count selects count calibration even when a field model exists.
    pub fn scoring_params_for_query(
        &self,
        table: &str,
        field: &str,
        query: &str,
        expected_relevant: Option<f64>,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.with_direct_table_read(table, |engine, name, _| {
            engine.query_bm25_params(name, table, field, query, expected_relevant)
        })
    }

    pub(crate) fn query_bm25_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
        query: &str,
        count: Option<f64>,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.validate_text_search_field(table, field)?;
        if count.is_none() {
            if let Some(params) =
                self.explicit_query_bm25_params(table, signal_table, field, query)?
            {
                return Ok(params);
            }
        }
        self.observe_calibration_population(table)?;
        uqa_execution::query::retrieval::calibration::calibrate_text_leaf(
            self.table_doc_count(table)?,
            count,
            self.work_mem_bytes()?,
            self.cancellation_token(),
            |visit| {
                self.visit_search_leaf(
                    table,
                    field,
                    query,
                    &uqa_scoring::ScoringMode::default(),
                    visit,
                )
            },
        )
    }

    /// Resolve an explicit corpus model without a query. For the query-local search default, use `search_with_scoring_mode` or `scoring_params_for_query`.
    pub fn resolve_scoring_mode(
        &self,
        table: &str,
        field: &str,
        mode: uqa_sql::retrieval::TextScoringMode,
    ) -> Result<uqa_scoring::ScoringMode, SQLError> {
        use uqa_sql::retrieval::TextScoringMode;
        match mode {
            TextScoringMode::BM25 => Ok(uqa_scoring::ScoringMode::default()),
            TextScoringMode::BayesianBM25WithCount(_) => Err(SQLError::TypeMismatch(
                "a query is required for count calibration; use search_with_scoring_mode".into(),
            )),
            TextScoringMode::BayesianBM25 => self
                .bayesian_params_for(table, field)
                .map(uqa_scoring::ScoringMode::BayesianBM25),
        }
    }

    pub(crate) fn clear_bayesian_params_cache(&self) {
        self.runtime.bayesian_params_cache.write().clear();
    }

    /// Resolve the Bayesian BM25 calibration for `table.field`.
    ///
    /// Saved parameters win. Absent or stale auto-estimated parameters trigger a corpus-driven estimation. Writable transactions persist it for subsequent queries; read-only transactions use it without publication. The raw-score identity calibration (`alpha = 1, beta = 0`) never silently ships a score for a populated field. Parameters written by the online learner carry no `estimated_doc_count` stamp and are never overwritten automatically.
    pub fn bayesian_params_for(
        &self,
        table: &str,
        field: &str,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.with_direct_table_query(table, false, |engine, name, _| {
            engine.bayesian_params_for_signal(name, table, field)
        })
    }

    pub(super) fn bayesian_params_for_signal(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.validate_text_search_field(table, field)?;
        if let Some(params) = self.load_fresh_bayesian_params(table, signal_table, field)? {
            return Ok(params);
        }
        if self.current_transaction_is_read_only() {
            return self.resolve_missing_bayesian_params_in_transaction(table, signal_table, field);
        }

        // Estimation is a read/modify/write operation: reserve the durable
        // writer before taking the corpus and parameter snapshots, then
        // recheck in case another session populated a fresh estimate while
        // this caller waited for the writer. The common cached read above
        // deliberately avoids the writer lock.
        self.with_implicit_transaction(|engine| {
            engine.resolve_missing_bayesian_params_in_transaction(table, signal_table, field)
        })
    }

    pub(super) fn resolve_missing_bayesian_params_in_transaction(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
    ) -> Result<BayesianBM25Params, SQLError> {
        self.validate_text_search_field(table, field)?;
        if !self.current_transaction_is_read_only() {
            self.lock_scoring_parameter_write(&format!("{signal_table}.{field}"))?;
        }
        if let Some(params) = self.load_fresh_bayesian_params(table, signal_table, field)? {
            return Ok(params);
        }
        Ok(self
            .auto_estimate_params(table, signal_table, field)?
            .unwrap_or_default())
    }

    pub(super) fn load_fresh_bayesian_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        let key = format!("{signal_table}.{field}");
        let saved = match self.try_load_scoring_params(&key)? {
            Some(json) => Some(
                serde_json::from_str::<BTreeMap<String, f64>>(&json).map_err(|error| {
                    SQLError::Internal(format!(
                        "decode persisted scoring parameters `{key}`: {error}"
                    ))
                })?,
            ),
            None => None,
        };
        if let Some(params) = saved {
            let stamp = params.get("estimated_doc_count").copied();
            if is_explicit_model(&params) || !self.estimated_params_are_stale(table, stamp)? {
                return Ok(Some(resolve_saved_params(&params)));
            }
        }
        Ok(None)
    }

    /// A stamped estimate goes stale when the corpus grows or shrinks
    /// past [`ESTIMATE_STALENESS_FACTOR`]. Unstamped parameters (online
    /// learner output, hand-written values) never go stale.
    pub(super) fn estimated_params_are_stale(
        &self,
        table: &str,
        stamp: Option<f64>,
    ) -> Result<bool, SQLError> {
        let Some(stamped_doc_count) = stamp.filter(|value| value.is_finite() && *value > 0.0)
        else {
            return Ok(false);
        };
        let Some(table_state) = self
            .try_query_table(table)
            .map_err(|error| storage_sql_error("resolve search table", error))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let index = table_state.inverted_index.read();
        let index = uqa_execution::serializable::text::ObservedTextIndex::new(
            index.as_ref(),
            self.serializable_table_read(table)?,
            table_state.columns.snapshot(),
        );
        let current = index
            .doc_count()
            .map_err(|error| storage_sql_error("read indexed document count", error))?
            as f64;
        Ok(current >= stamped_doc_count * ESTIMATE_STALENESS_FACTOR
            || current <= stamped_doc_count / ESTIMATE_STALENESS_FACTOR)
    }

    /// Build coherent calibration pseudo-queries by sampling stored
    /// documents: each query takes the leading distinct analyzed terms
    /// of one document, so its terms co-occur the way real query terms
    /// do in relevant documents. Vocabulary-random sampling cannot
    /// model that co-occurrence, which flattens the fitted length
    /// slopes on sparse-vocabulary corpora. Documents are
    /// stride-sampled, so the result is deterministic per corpus.
    pub(super) fn sample_calibration_queries(
        &self,
        table: &str,
        field: &str,
        estimator: &UnsupervisedBm25ScoreEstimator,
    ) -> Result<Vec<Vec<TokenTermKey>>, SQLError> {
        let Some(table_state) = self
            .try_query_table(table)
            .map_err(|error| storage_sql_error("resolve calibration table", error))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let analyzer = table_state
            .inverted_index
            .read()
            .search_analyzer_revision(field)
            .map_err(|error| storage_sql_error("resolve calibration analyzer revision", error))?;
        let store = table_state.document_store.read();
        if let Some(read) = self.serializable_table_read(table)? {
            read.observe_scan()?;
        }
        let doc_ids = store
            .doc_ids()
            .map_err(|error| storage_sql_error("read calibration document ids", error))?;
        estimator.sample_document_queries(doc_ids, |doc_id| {
            let Some(uqa_core::Value::Str(text)) = store
                .get_field(doc_id, field)
                .map_err(|error| storage_sql_error("read calibration document field", error))?
            else {
                return Ok(None);
            };
            analyze_query_terms(&analyzer, &text)
                .map(Some)
                .map_err(|error| storage_sql_error("analyze calibration document field", error))
        })
    }

    /// Estimate unsupervised score-transform parameters from the field's indexed vocabulary and, in writable transactions, persist them with a document-count stamp. Returns `None` (without persisting) when the field has nothing to sample, so an empty table estimates on first real use.
    pub(super) fn auto_estimate_params(
        &self,
        table: &str,
        signal_table: &str,
        field: &str,
    ) -> Result<Option<BayesianBM25Params>, SQLError> {
        let table_state = self.require_query_table(table)?;
        let estimator = UnsupervisedBm25ScoreEstimator::default();
        let queries = self.sample_calibration_queries(table, field, &estimator)?;
        let (params, doc_count) = {
            let index = table_state.inverted_index.read();
            let index = uqa_execution::serializable::text::ObservedTextIndex::new(
                index.as_ref(),
                self.serializable_table_read(table)?,
                table_state.columns.snapshot(),
            );
            if index
                .doc_count()
                .map_err(|error| storage_sql_error("read indexed document count", error))?
                == 0
                || index
                    .vocabulary_keys(field)
                    .map_err(|error| storage_sql_error("read indexed vocabulary", error))?
                    .is_empty()
            {
                return Ok(None);
            }
            let params = if queries.is_empty() {
                estimator.estimate(&index, field, BM25Params::default())
            } else {
                estimator.estimate_with_query_keys(&index, field, BM25Params::default(), &queries)
            }
            .map_err(|error| {
                storage_sql_error("estimate BM25 score-transform parameters", error)
            })?;
            let doc_count = index
                .doc_count()
                .map_err(|error| storage_sql_error("read indexed document count", error))?;
            (params, doc_count)
        };
        if self.current_transaction_is_read_only() {
            return Ok(Some(params));
        }
        let values = BTreeMap::from([
            ("alpha".to_string(), params.alpha),
            ("beta".to_string(), params.beta),
            ("base_rate".to_string(), params.base_rate),
            ("calibration_tokens".to_string(), params.calibration_tokens),
            ("beta_slope".to_string(), params.beta_slope),
            ("sigma_slope".to_string(), params.sigma_slope),
            ("estimated_doc_count".to_string(), doc_count as f64),
        ]);
        let json = serde_json::to_string(&values)
            .map_err(|error| SQLError::Internal(format!("serialize scoring params: {error}")))?;
        self.save_scoring_params_inner(&format!("{signal_table}.{field}"), &json)?;
        Ok(Some(params))
    }
}
