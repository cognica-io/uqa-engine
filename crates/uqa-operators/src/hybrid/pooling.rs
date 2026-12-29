//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Materialized joint evidence and count consistency over the candidate union.

use super::evidence::{visit_bound_inputs, EvidenceInput};
use super::{
    Arc, ExecutionContext, IndexStats, Operator, OperatorResult, Payload, PostingEntry,
    PostingList, StorageBackendError, StorageBackendResult,
};
use uqa_fusion::{fit_post_fusion_count, EvidencePool};
use uqa_scoring::{query_calibration::QueryCalibrationResult, PriorLogit};

/// A prior enters once. Alternatively, the expected count fixes the
/// intercept across all candidate documents before any top-k truncation.
#[derive(Debug, Clone, Copy)]
pub enum FusionCalibration {
    Prior(PriorLogit),
    Count {
        expected_relevant: f64,
        omega_col: f64,
        eps_v: f64,
    },
}

pub struct PooledEvidenceOperator {
    pub signals: Vec<(Arc<dyn Operator>, EvidenceInput)>,
    pub pool: EvidencePool,
    pub calibration: FusionCalibration,
    pub top_k: Option<usize>,
}

impl Operator for PooledEvidenceOperator {
    fn execute(&self, ctx: &ExecutionContext) -> OperatorResult {
        execute(
            ctx,
            self.signals.iter().map(|(input, _)| input),
            |i| self.signals[i].1,
            &self.pool,
            self.calibration,
            self.top_k,
        )
    }

    fn cost_estimate(&self, stats: &IndexStats) -> f64 {
        self.signals
            .iter()
            .map(|(input, _)| input.cost_estimate(stats))
            .sum()
    }
}

fn scoring_error(error: uqa_scoring::ScoringError) -> StorageBackendError {
    StorageBackendError::backend("evidence pooling", error)
}

pub(super) fn execute<'a>(
    ctx: &ExecutionContext,
    signals: impl Iterator<Item = &'a Arc<dyn Operator>>,
    domain: impl Fn(usize) -> EvidenceInput,
    pool: &EvidencePool,
    calibration: FusionCalibration,
    top_k: Option<usize>,
) -> OperatorResult {
    let lists: Vec<_> = signals
        .map(|signal| signal.execute(ctx))
        .collect::<StorageBackendResult<_>>()?;
    if lists.is_empty() {
        return Err(StorageBackendError::Other(
            "evidence pooling requires a signal".into(),
        ));
    }
    let mut entries = Vec::new();
    visit_bound_inputs(
        lists.len(),
        domain,
        |signal| {
            Ok::<_, StorageBackendError>(
                lists[signal]
                    .iter()
                    .map(|entry| Ok(uqa_core::ScoredEntry::from_entry(entry))),
            )
        },
        |evidence| match calibration {
            FusionCalibration::Prior(prior) => {
                pool.posterior_logit(prior, evidence).map_err(scoring_error)
            }
            FusionCalibration::Count { .. } => pool
                .pool(evidence)
                .map(uqa_fusion::PooledEvidence::value)
                .map_err(scoring_error),
        },
        |entry| {
            entries.push(PostingEntry::new(
                entry.doc_id,
                Payload::with_score(entry.score),
            ));
            Ok(())
        },
    )?;
    let fit = if let FusionCalibration::Count {
        expected_relevant,
        omega_col,
        eps_v,
    } = calibration
    {
        let scores = entries
            .iter()
            .map(|entry| entry.payload.score)
            .collect::<Vec<_>>();
        let fit = fit_post_fusion_count(&scores, expected_relevant, omega_col, eps_v)
            .map_err(scoring_error)?;
        if fit == QueryCalibrationResult::InfeasibleCount {
            return Err(StorageBackendError::Other(
                "infeasible post-fusion relevance count".into(),
            ));
        }
        Some(fit)
    } else {
        None
    };

    // A finite common offset preserves order. Rounding the probabilities before
    // selection can turn distinct scores into ties at either end of the scale.
    if let Some(k) = top_k.filter(|&k| k < entries.len()) {
        if matches!(fit, Some(QueryCalibrationResult::ZeroCount)) {
            // All documents really tie. The union is already in document order.
            entries.truncate(k);
        } else {
            let logits = PostingList::from_sorted_unchecked(entries);
            entries = logits.ranked().select_top_k(k).into_iter().collect();
        }
    }
    for entry in &mut entries {
        let score = entry.payload.score;
        entry.payload.score = match &fit {
            None => uqa_scoring::PosteriorProbability::from_logit(score)
                .map_err(scoring_error)?
                .value(),
            Some(model) => model.posterior(score).ok_or_else(|| {
                StorageBackendError::Other("no posterior for a candidate document".into())
            })?,
        };
    }
    Ok(PostingList::from_sorted_unchecked(entries))
}
