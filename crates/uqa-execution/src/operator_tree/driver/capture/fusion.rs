//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded inputs at the exact evidence boundary, before document delivery.

use super::super::{operator_execution_error, SQLError};
use super::{
    CapturedScoredEntries, DriverResult, OperatorTree, PhysicalRetrievalDriver, ScoredEntryCapture,
    TextScoringMode,
};
use uqa_fusion::BayesianEvidenceFusion;
use uqa_operators::hybrid::evidence::{visit_exact_inputs, EvidenceInput, EvidenceVisitError};

#[cfg(test)]
mod tests;

impl PhysicalRetrievalDriver<'_> {
    pub(in crate::operator_tree::driver) fn capture_exact_fusion(
        &self,
        signals: &[OperatorTree],
        explicit_base_rate: Option<f64>,
        bytes: usize,
    ) -> DriverResult<CapturedScoredEntries> {
        if signals.is_empty() {
            return Err(SQLError::TypeMismatch(
                "BayesianEvidenceFusion requires at least one signal".into(),
            ));
        }
        let branch_bytes = bytes / signals.len().saturating_add(2);
        let workers = signals
            .iter()
            .map(|signal| {
                move || self.with_diagnostics(|| self.capture_exact_signal(signal, branch_bytes))
            })
            .collect::<Vec<_>>();
        let inputs = self
            .parallel
            .execute_branches(&workers)
            .into_iter()
            .collect::<DriverResult<Vec<_>>>()?;
        fuse_captured(
            inputs,
            explicit_base_rate,
            bytes,
            self.context.runtime.cancellation_token(),
            || self.bridge_score_context(),
        )
    }

    fn capture_exact_signal(
        &self,
        signal: &OperatorTree,
        bytes: usize,
    ) -> DriverResult<(CapturedScoredEntries, Option<f64>, EvidenceInput)> {
        let (raw, model) = match signal {
            OperatorTree::Term {
                query,
                field,
                scoring:
                    Some(
                        scoring @ (TextScoringMode::BayesianBM25
                        | TextScoringMode::BayesianBM25WithCount(_)),
                    ),
                top_k: None,
            } => {
                let count = scoring.expected_relevant();
                if let Some((rows, prior)) =
                    self.capture_configured_signal(query, field.as_deref(), count, bytes, true)?
                {
                    return Ok((rows, prior, EvidenceInput::Probability));
                }
                self.capture_lexical_model(query, field.as_deref(), count, bytes)?
            }
            OperatorTree::BayesianScore {
                source,
                field,
                expected_relevant,
            } => {
                let (raw, units) = self.execute_counted_text_query(source)?;
                let model =
                    self.scored_query_params(field.as_deref(), *expected_relevant, units, || {
                        raw.iter().map(|entry| entry.payload.score)
                    })?;
                (self.capture_vector_postings(raw, bytes)?, model)
            }
            OperatorTree::CosineProbability(source) => {
                let rows =
                    self.capture_vector_postings(self.execute_cosine_evidence(source)?, bytes)?;
                return Ok((rows, None, EvidenceInput::Probability));
            }
            other => {
                let rows = if super::tree::complete_scored_tree(other) {
                    self.capture_fusion_signal(other, bytes)?.0
                } else {
                    self.capture_vector_postings(self.execute_posting_node(other)?, bytes)?
                };
                return Ok((rows, None, EvidenceInput::Probability));
            }
        };
        Ok((
            raw,
            (model.base_rate > 0.0).then_some(model.base_rate),
            EvidenceInput::Lexical(model.evidence_params()),
        ))
    }

    pub(super) fn capture_evidence_signals(
        &self,
        signals: &[OperatorTree],
        bytes: usize,
    ) -> DriverResult<Vec<(CapturedScoredEntries, Option<f64>)>> {
        let branch_bytes = bytes / signals.len().saturating_add(2);
        let workers = signals
            .iter()
            .map(|signal| {
                move || self.with_diagnostics(|| self.capture_fusion_signal(signal, branch_bytes))
            })
            .collect::<Vec<_>>();
        // All branches finish before the original first-error selection and prior validation.
        self.parallel
            .execute_branches(&workers)
            .into_iter()
            .collect()
    }

    fn capture_fusion_signal(
        &self,
        signal: &OperatorTree,
        bytes: usize,
    ) -> DriverResult<(CapturedScoredEntries, Option<f64>)> {
        match signal {
            OperatorTree::Term {
                query,
                field,
                scoring:
                    Some(
                        scoring @ (TextScoringMode::BayesianBM25
                        | TextScoringMode::BayesianBM25WithCount(_)),
                    ),
                top_k: None,
            } => self.capture_bayesian_evidence(
                query,
                field.as_deref(),
                scoring.expected_relevant(),
                bytes,
            ),
            OperatorTree::CosineProbability(source) => self
                .capture_vector_postings(self.execute_cosine_evidence(source)?, bytes)
                .map(|rows| (rows, None)),
            other => self.capture_tree(other, bytes).map(|rows| (rows, None)),
        }
    }

    pub(in crate::operator_tree::driver) fn capture_bayesian_evidence(
        &self,
        query: &str,
        field: Option<&str>,
        count: Option<f64>,
        bytes: usize,
    ) -> DriverResult<(CapturedScoredEntries, Option<f64>)> {
        if let Some(signal) = self.capture_configured_signal(query, field, count, bytes, true)? {
            return Ok(signal);
        }
        let (raw, model) = self.capture_lexical_model(query, field, count, bytes / 2)?;
        let rows = self.transform_lexical_scores(raw, model.evidence_params(), bytes / 2)?;
        Ok((rows, (model.base_rate > 0.0).then_some(model.base_rate)))
    }
}

fn fuse_captured<C>(
    inputs: Vec<(CapturedScoredEntries, Option<f64>, EvidenceInput)>,
    explicit_base_rate: Option<f64>,
    bytes: usize,
    cancellation: uqa_core::CancellationToken,
    bridge: impl FnOnce() -> DriverResult<C>,
) -> DriverResult<CapturedScoredEntries> {
    let priors = inputs
        .iter()
        .filter_map(|(_, prior, _)| *prior)
        .collect::<Vec<_>>();
    let base_rate = match explicit_base_rate {
        Some(prior) => prior,
        None => super::super::fusion::resolve_exact_signal_prior(&priors)?.unwrap_or(0.5),
    };
    let _context = bridge()?;
    let fusion = BayesianEvidenceFusion::new(base_rate)
        .map_err(|error| operator_execution_error("BayesianEvidenceFusion", error))?;
    let mut output = ScoredEntryCapture::new(bytes / inputs.len().saturating_add(2), cancellation)?;
    visit_exact_inputs(
        &fusion,
        inputs.len(),
        |signal| inputs[signal].2,
        |signal| inputs[signal].0.replay(),
        |entry| output.push(entry),
    )
    .map_err(|error| match error {
        EvidenceVisitError::Input(error) | EvidenceVisitError::Output(error) => error,
        EvidenceVisitError::Fusion(error) => {
            operator_execution_error("BayesianEvidenceFusion", error)
        }
    })?;
    output.finish()
}
