//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Supervised and unsupervised scoring-parameter updates.

use uqa_storage::InvertedIndex;

use super::{
    storage_sql_error, BM25Params, BTreeMap, DocId, Engine, ParameterLearner, SQLError,
    ScoringMode, UnsupervisedBm25ScoreEstimator,
};

impl Engine {
    pub fn learn_scoring_params(
        &self,
        table: &str,
        field: &str,
        query: &str,
        labels: &[u8],
    ) -> Result<std::collections::BTreeMap<String, f64>, SQLError> {
        self.with_implicit_transaction(|engine| {
            let ids = engine.calibration_doc_ids(table)?;
            if labels.len() != ids.len() {
                return Err(SQLError::TypeMismatch(format!(
                    "labels length ({}) must match document count ({})",
                    labels.len(),
                    ids.len()
                )));
            }
            let judgments = ids.iter().copied().zip(labels.iter().copied()).collect();
            engine.fit_judged_queries(table, field, &ids, [(query, &judgments)])
        })
    }

    /// Fit one field model to judged (query, internal document ID) pairs in one snapshot.
    /// Only supplied pairs enter the fit, including judged documents with no term match.
    pub fn learn_scoring_params_many(
        &self,
        table: &str,
        field: &str,
        judgments: &BTreeMap<String, BTreeMap<DocId, u8>>,
    ) -> Result<BTreeMap<String, f64>, SQLError> {
        self.with_implicit_transaction(|engine| {
            let ids = engine.calibration_doc_ids(table)?;
            engine.fit_judged_queries(
                table,
                field,
                &ids,
                judgments.iter().map(|(q, ys)| (q.as_str(), ys)),
            )
        })
    }

    fn fit_judged_queries<'a>(
        &self,
        table: &str,
        field: &str,
        ids: &[DocId],
        judgments: impl IntoIterator<Item = (&'a str, &'a BTreeMap<DocId, u8>)>,
    ) -> Result<BTreeMap<String, f64>, SQLError> {
        self.validate_text_search_field(table, field)?;
        let (mut scores, mut labels_f) = (Vec::new(), Vec::new());
        for (query, judged) in judgments {
            // Retain scores only for rows carrying labels. The index streams the complete query support.
            let start = scores.len();
            for (&id, &label) in judged {
                if ids.binary_search(&id).is_err() {
                    return Err(SQLError::TypeMismatch(format!(
                        "unknown document ID {id} for {table}"
                    )));
                }
                if label > 1 {
                    return Err(SQLError::TypeMismatch(
                        "labels must contain only 0 or 1".into(),
                    ));
                }
                labels_f.push(f64::from(label));
            }
            let offsets: BTreeMap<_, _> =
                judged.keys().zip(start..).map(|(&id, i)| (id, i)).collect();
            scores.resize(labels_f.len(), 0.0);
            self.visit_search_leaf(table, field, query, &ScoringMode::default(), &mut |row| {
                if let Some(&index) = offsets.get(&row.doc_id) {
                    scores[index] = row.score;
                }
                Ok(())
            })?;
        }
        let mut learner = ParameterLearner::default();
        let params = learner
            .fit_with_options(&scores, &labels_f)
            .map_err(|error| {
                SQLError::TypeMismatch(format!("learn scoring parameters: {error}"))
            })?;
        let json = serde_json::to_string(&params)
            .map_err(|err| SQLError::Internal(format!("serialize scoring params: {err}")))?;
        self.save_scoring_params(&format!("{table}.{field}"), &json)?;
        Ok(params)
    }

    /// Estimate and persist an unsupervised BM25 score transform from a
    /// field's indexed vocabulary and raw score distribution.
    pub fn estimate_scoring_params(
        &self,
        table: &str,
        field: &str,
        n_samples: usize,
        tokens_per_query: usize,
        seed: i64,
    ) -> Result<BTreeMap<String, f64>, SQLError> {
        self.with_implicit_transaction(|engine| {
            engine.estimate_scoring_params_inner(table, field, n_samples, tokens_per_query, seed)
        })
    }

    pub(super) fn estimate_scoring_params_inner(
        &self,
        table: &str,
        field: &str,
        n_samples: usize,
        tokens_per_query: usize,
        seed: i64,
    ) -> Result<BTreeMap<String, f64>, SQLError> {
        if n_samples == 0 || tokens_per_query == 0 {
            return Err(SQLError::TypeMismatch(
                "n_samples and tokens_per_query must be positive".into(),
            ));
        }
        if n_samples.checked_mul(tokens_per_query).is_none() {
            return Err(SQLError::TypeMismatch(
                "n_samples * tokens_per_query exceeds usize".into(),
            ));
        }
        self.validate_text_search_field(table, field)?;
        let Some(table_state) = self
            .try_table(table)
            .map_err(|error| storage_sql_error("resolve scoring table", error))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let estimator = UnsupervisedBm25ScoreEstimator::new(n_samples, tokens_per_query, seed)
            .map_err(|error| SQLError::TypeMismatch(error.to_string()))?;
        let queries = self.sample_calibration_queries(table, field, &estimator)?;
        let (params, doc_count) = {
            let index = table_state.inverted_index.read();
            let index = uqa_execution::serializable::text::ObservedTextIndex::new(
                index.as_ref(),
                self.serializable_table_read(table)?,
                table_state.columns.snapshot(),
            );
            let params = if queries.is_empty() {
                estimator.estimate(&index, field, BM25Params::default())
            } else {
                estimator.estimate_with_query_keys(&index, field, BM25Params::default(), &queries)
            }
            .map_err(|error| storage_sql_error("estimate Bayesian BM25 parameters", error))?;
            let doc_count = index
                .doc_count()
                .map_err(|error| storage_sql_error("read indexed document count", error))?;
            (params, doc_count)
        };
        let values = BTreeMap::from([
            ("alpha".to_string(), params.alpha),
            ("beta".to_string(), params.beta),
            ("base_rate".to_string(), params.base_rate),
            ("calibration_tokens".to_string(), params.calibration_tokens),
            ("beta_slope".to_string(), params.beta_slope),
            ("sigma_slope".to_string(), params.sigma_slope),
            ("estimated_doc_count".to_string(), doc_count as f64),
            (super::calibration::USE_FIELD_MODEL.to_string(), 1.0),
        ]);
        let json = serde_json::to_string(&values)
            .map_err(|err| SQLError::Internal(format!("serialize scoring params: {err}")))?;
        self.save_scoring_params(&format!("{table}.{field}"), &json)?;
        Ok(values)
    }

    pub fn update_scoring_params(
        &self,
        table: &str,
        field: &str,
        score: f64,
        label: u8,
    ) -> Result<(), SQLError> {
        self.with_implicit_transaction(|engine| {
            engine.update_scoring_params_inner(table, field, score, label)
        })
    }

    pub(super) fn update_scoring_params_inner(
        &self,
        table: &str,
        field: &str,
        score: f64,
        label: u8,
    ) -> Result<(), SQLError> {
        self.validate_text_search_field(table, field)?;
        if !score.is_finite() {
            return Err(SQLError::TypeMismatch(
                "score must be a finite raw BM25 score".into(),
            ));
        }
        if label > 1 {
            return Err(SQLError::TypeMismatch("label must be 0 or 1".into()));
        }
        let key = format!("{table}.{field}");
        self.lock_scoring_parameter_write(&key)?;
        let saved = self.load_scoring_params(&key)?;
        let mut values = saved
            .as_deref()
            .map(serde_json::from_str::<BTreeMap<String, f64>>)
            .transpose()
            .map_err(|err| {
                SQLError::Internal(format!(
                    "decode persisted scoring parameters `{key}`: {err}"
                ))
            })?
            .unwrap_or_default();
        let mut learner = if values.is_empty() {
            ParameterLearner::default()
        } else {
            let current = super::calibration::resolve_saved_params(&values);
            ParameterLearner::new(
                current.alpha,
                current.beta,
                (current.base_rate > 0.0).then_some(current.base_rate),
            )
            .map_err(|err| SQLError::TypeMismatch(err.to_string()))?
        };
        learner
            .update(score, f64::from(label), 0.1)
            .map_err(|error| SQLError::Internal(format!("update scoring parameters: {error}")))?;
        if values.contains_key("estimated_doc_count") {
            values.insert(super::calibration::USE_FIELD_MODEL.into(), 1.0);
        }
        values.extend(learner.params());
        let json = serde_json::to_string(&values)
            .map_err(|err| SQLError::Internal(format!("serialize scoring params: {err}")))?;
        self.save_scoring_params(&key, &json)
    }
}
