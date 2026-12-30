//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependence among signed evidence logits. The constructors bind validated
//! model parameters once so per-document pooling requires no matrix work.

use crate::bayesian_evidence::checked_sum;
use uqa_scoring::{EvidenceLogit, ScoringError, ScoringResult};

/// Only a model that establishes a likelihood ratio can produce `LLR`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PooledEvidence {
    LLR(EvidenceLogit),
    Empirical(f64),
}

impl PooledEvidence {
    #[must_use]
    pub const fn value(self) -> f64 {
        match self {
            Self::LLR(logit) => logit.value(),
            Self::Empirical(score) => score,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Model {
    Independent,
    Equicorrelated(f64),
    Precision(Box<[f64]>),
    Empirical(f64),
}

/// A fixed model of dependence conditional on the relevance class.
#[derive(Debug, Clone, PartialEq)]
pub struct EvidencePool(Model);

fn invalid(message: &str) -> ScoringError {
    ScoringError::InvalidInput(message.into())
}

impl EvidencePool {
    #[must_use]
    pub const fn independent() -> Self {
        Self(Model::Independent)
    }

    /// Gaussian evidence with the same conditional variance in every
    /// channel and a common nonnegative pairwise correlation.
    pub fn equicorrelated_gaussian(correlation: f64) -> ScoringResult<Self> {
        if !(0.0..1.0).contains(&correlation) {
            return Err(invalid(
                "equal-strength Gaussian correlation must be in [0, 1)",
            ));
        }
        Ok(Self(Model::Equicorrelated(correlation)))
    }

    /// Validate the inverse conditional correlation matrix P and compute
    /// weights `(P * sigma)[i] / sigma[i]`. Each sigma is the strictly positive
    /// conditional standard deviation of one marginal log likelihood ratio.
    pub fn gaussian_precision(
        sigma: &[f64],
        precision: &[impl AsRef<[f64]>],
    ) -> ScoringResult<Self> {
        let n = sigma.len();
        if n == 0 || precision.len() != n || sigma.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            return Err(invalid(
                "one positive finite deviation is required per precision row",
            ));
        }
        validate_precision(precision)?;
        let weights = precision
            .iter()
            .zip(sigma)
            .map(|(row, &sd)| {
                let product = row
                    .as_ref()
                    .iter()
                    .zip(sigma)
                    .map(|(&p, &s)| p * s)
                    .sum::<f64>();
                product / sd
            })
            .collect::<Vec<_>>();
        if weights.iter().any(|v| !v.is_finite()) {
            return Err(ScoringError::ArithmeticOverflow(
                "non-finite Gaussian pool weight".into(),
            ));
        }
        Ok(Self(Model::Precision(weights.into_boxed_slice())))
    }

    /// Apply the same effective channel count to an observed correlation.
    /// This adjustment alone does not establish a likelihood ratio.
    pub fn empirical_correlation(correlation: f64) -> ScoringResult<Self> {
        if !(0.0..=1.0).contains(&correlation) {
            return Err(invalid("empirical correlation must be in [0, 1]"));
        }
        Ok(Self(Model::Empirical(correlation)))
    }

    /// Apply a single prior in log-odds units after accounting for dependence.
    pub fn posterior(
        &self,
        prior: uqa_scoring::PriorLogit,
        values: &[EvidenceLogit],
    ) -> ScoringResult<uqa_scoring::PosteriorProbability> {
        uqa_scoring::PosteriorProbability::from_logit(self.posterior_logit(prior, values)?)
    }

    /// Retain the finite log odds for selection before the posterior rounds to zero or one.
    pub fn posterior_logit(
        &self,
        prior: uqa_scoring::PriorLogit,
        values: &[EvidenceLogit],
    ) -> ScoringResult<f64> {
        let result = if self.0 == Model::Independent {
            crate::BayesianEvidenceFusion::from_prior_logit(prior).posterior_logit(values)
        } else {
            checked_sum(prior.value(), std::iter::once(self.pool(values)?.value()))
        };
        result.map_err(|error| ScoringError::ArithmeticOverflow(error.to_string()))
    }

    /// Pool one joint observation in the same channel order used to bind the model.
    pub fn pool(&self, values: &[EvidenceLogit]) -> ScoringResult<PooledEvidence> {
        if values.is_empty() {
            return Err(invalid("evidence pooling requires a signal"));
        }
        let sum = |weights: Option<&[f64]>| {
            checked_sum(
                0.0,
                values
                    .iter()
                    .enumerate()
                    .map(|(i, x)| weights.map_or(x.value(), |w| x.value() * w[i])),
            )
            .map_err(|error| ScoringError::ArithmeticOverflow(error.to_string()))
        };
        let score = match &self.0 {
            Model::Independent => sum(None)?,
            Model::Precision(weights) => {
                if weights.len() != values.len() {
                    return Err(invalid(
                        "Gaussian channel count differs from the precision dimension",
                    ));
                }
                sum(Some(weights))?
            }
            Model::Equicorrelated(r) | Model::Empirical(r) => {
                let adjusted = sum(None)? / (1.0 + (values.len() - 1) as f64 * r);
                if matches!(self.0, Model::Empirical(_)) {
                    return Ok(PooledEvidence::Empirical(adjusted));
                }
                adjusted
            }
        };
        EvidenceLogit::new(score).map(PooledEvidence::LLR)
    }
}

/// A precision must be positive definite and its inverse must have unit
/// diagonal. For P = L L^T, that diagonal is the squared column norms of
/// L^-1. Solve one triangular system per column without forming the inverse.
fn validate_precision(precision: &[impl AsRef<[f64]>]) -> ScoringResult<()> {
    let n = precision.len();
    if precision
        .iter()
        .any(|row| row.as_ref().len() != n || row.as_ref().iter().any(|x| !x.is_finite()))
    {
        return Err(invalid("precision must be a finite square matrix"));
    }
    let mut lower: Vec<Vec<f64>> = Vec::with_capacity(n);
    for (i, row) in precision.iter().enumerate() {
        let row = row.as_ref();
        let mut factor = Vec::with_capacity(i + 1);
        for (j, previous) in lower.iter().enumerate() {
            if row[j] != precision[j].as_ref()[i] {
                return Err(invalid("precision must be symmetric"));
            }
            let dot = factor
                .iter()
                .zip(previous)
                .map(|(&x, &y)| x * y)
                .sum::<f64>();
            factor.push((row[j] - dot) / previous[j]);
        }
        let pivot = row[i] - factor.iter().map(|x| x * x).sum::<f64>();
        if !pivot.is_finite() || pivot <= 0.0 {
            return Err(invalid("precision must be positive definite"));
        }
        factor.push(pivot.sqrt());
        lower.push(factor);
    }
    let mut column = vec![0.0; n];
    for start in 0..n {
        column[start] = lower[start][start].recip();
        for (i, row) in lower.iter().enumerate().skip(start + 1) {
            let dot = row[start..i]
                .iter()
                .zip(&column[start..i])
                .map(|(&x, &y)| x * y)
                .sum::<f64>();
            column[i] = -dot / row[i];
        }
        let variance = column[start..].iter().map(|x| x * x).sum::<f64>();
        // Allow accumulated rounding from the factorization and triangular solve.
        if !variance.is_finite() || (variance - 1.0).abs() > f64::EPSILON.sqrt() * n as f64 {
            return Err(invalid("inverse precision must be a correlation matrix"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
