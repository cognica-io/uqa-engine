//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Supervised fitting for query-level Bayesian BM25 calibration.
//!
//! The fitted posterior is the same transform used by
//! `BayesianBM25Scorer`: `sigmoid(alpha * (raw_bm25_score - beta))`.
//! Any intercept the labels call for is absorbed into `beta`. The
//! `base_rate` is not a model term: batch fitting uses the observed label fraction, while online updates
//! track changes using the supplied learning rate. Fusion applies this prior once.

use std::collections::BTreeMap;

use crate::error::{invalid_input, require_finite, require_probability};
use crate::prob::sigmoid;
use crate::{ScoringError, ScoringResult};

#[derive(Debug, Clone)]
pub struct ParameterLearner {
    alpha: f64,
    beta: f64,
    base_rate: Option<f64>,
}

impl ParameterLearner {
    pub fn new(alpha: f64, beta: f64, base_rate: Option<f64>) -> ScoringResult<Self> {
        require_finite(alpha, "alpha")?;
        if alpha <= 0.0 {
            return Err(invalid_input(format!(
                "alpha must be positive, got {alpha}"
            )));
        }
        require_finite(beta, "beta")?;
        if let Some(base_rate) = base_rate {
            require_probability(base_rate, "base_rate")?;
            if base_rate == 0.0 || base_rate == 1.0 {
                return Err(invalid_input(format!(
                    "base_rate must be strictly between 0 and 1, got {base_rate}"
                )));
            }
        }
        Ok(Self {
            alpha,
            beta,
            base_rate,
        })
    }

    pub fn alpha(&self) -> f64 {
        self.alpha
    }

    pub fn beta(&self) -> f64 {
        self.beta
    }

    pub fn base_rate(&self) -> Option<f64> {
        self.base_rate
    }

    pub fn params(&self) -> BTreeMap<String, f64> {
        BTreeMap::from([
            ("alpha".to_string(), self.alpha),
            ("beta".to_string(), self.beta),
            ("base_rate".to_string(), self.base_rate.unwrap_or(0.0)),
        ])
    }

    pub fn probability(&self, raw_score: f64) -> ScoringResult<f64> {
        require_finite(raw_score, "raw_score")?;
        let centered = raw_score - self.beta;
        let logit = self.alpha * centered;
        if !centered.is_finite() || !logit.is_finite() {
            return Err(ScoringError::ArithmeticOverflow(format!(
                "learner logit is not finite for score {raw_score}"
            )));
        }
        Ok(sigmoid(logit))
    }

    /// Apply one exact logistic-loss gradient step to a raw BM25 score.
    pub fn update(&mut self, raw_score: f64, label: f64, learning_rate: f64) -> ScoringResult<()> {
        require_finite(raw_score, "raw_score")?;
        require_probability(label, "label")?;
        require_finite(learning_rate, "learning_rate")?;
        if learning_rate <= 0.0 {
            return Err(invalid_input(format!(
                "learning_rate must be positive, got {learning_rate}"
            )));
        }

        let error = self.probability(raw_score)? - label;
        let alpha_before = self.alpha;
        let beta_before = self.beta;
        let gradient = error * (raw_score - beta_before);
        // Shorten a descending step before it crosses the positive-slope boundary.
        let step = if gradient > 0.0 {
            learning_rate.min(0.5 * alpha_before / gradient)
        } else {
            learning_rate
        };
        let next_alpha = self.alpha - step * gradient;
        let next_beta = self.beta + step * error * alpha_before;
        if !next_alpha.is_finite() || next_alpha <= 0.0 || !next_beta.is_finite() {
            return Err(ScoringError::ArithmeticOverflow(format!(
                "gradient update produced invalid parameters alpha={next_alpha}, beta={next_beta}"
            )));
        }

        let next_base_rate = if let Some(base_rate) = self.base_rate {
            let updated = base_rate + learning_rate * (label - base_rate);
            if !updated.is_finite() || updated <= 0.0 || updated >= 1.0 {
                return Err(ScoringError::ArithmeticOverflow(format!(
                    "gradient update produced invalid base_rate={updated}"
                )));
            }
            Some(updated)
        } else {
            None
        };

        self.alpha = next_alpha;
        self.beta = next_beta;
        self.base_rate = next_base_rate;
        Ok(())
    }

    pub fn fit(
        &mut self,
        raw_scores: &[f64],
        labels: &[f64],
        learning_rate: f64,
        epochs: usize,
    ) -> ScoringResult<BTreeMap<String, f64>> {
        if raw_scores.len() != labels.len() {
            return Err(invalid_input(format!(
                "raw_scores length {} does not match labels length {}",
                raw_scores.len(),
                labels.len()
            )));
        }
        require_finite(learning_rate, "learning_rate")?;
        if learning_rate <= 0.0 {
            return Err(invalid_input(format!(
                "learning_rate must be positive, got {learning_rate}"
            )));
        }
        for (index, raw_score) in raw_scores.iter().copied().enumerate() {
            require_finite(raw_score, &format!("raw_scores[{index}]"))?;
        }
        for (index, label) in labels.iter().copied().enumerate() {
            require_probability(label, &format!("labels[{index}]"))?;
        }

        if epochs == 0 {
            return Ok(self.params());
        }
        let n = raw_scores.len() as f64;
        let rate = labels.iter().sum::<f64>() / n;
        if !(rate > 0.0 && rate < 1.0) {
            return Err(invalid_input(
                "a finite supervised calibration requires positive and negative labels",
            ));
        }
        let mean = raw_scores.iter().sum::<f64>() / n;
        let spread = (raw_scores.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / n).sqrt();
        let log_odds = rate.ln() - (-rate).ln_1p();
        let (alpha, beta) = if spread == 0.0 {
            (self.alpha, mean - log_odds / self.alpha)
        } else {
            let (slope, intercept) = fit_standardized(
                raw_scores,
                labels,
                mean,
                spread,
                log_odds,
                learning_rate,
                epochs,
            )?;
            let alpha = slope / spread;
            (alpha, mean - intercept / alpha)
        };
        *self = Self::new(alpha, beta, self.base_rate.map(|_| rate))?;
        Ok(self.params())
    }

    pub fn fit_with_options(
        &mut self,
        raw_scores: &[f64],
        labels: &[f64],
    ) -> ScoringResult<BTreeMap<String, f64>> {
        self.fit(raw_scores, labels, 1.0, 50)
    }
}

/// Penalize extreme standardized slopes on both sides of the unit-slope convention.
/// The strictly convex penalty keeps the fit finite for separable and reversed labels.
/// The unpenalized intercept makes the fitted probability mass match the label count.
fn fit_standardized(
    scores: &[f64],
    labels: &[f64],
    mean: f64,
    spread: f64,
    mut intercept: f64,
    learning_rate: f64,
    epochs: usize,
) -> ScoringResult<(f64, f64)> {
    const RIDGE: f64 = 1e-3;
    let mut slope = 1.0_f64;
    let objective = |a: f64, b: f64| {
        let mut loss = RIDGE * (0.5 * a * a - a.ln());
        for (&score, &label) in scores.iter().zip(labels) {
            let t = a.mul_add((score - mean) / spread, b);
            loss += t.max(0.0) - label * t + (-t.abs()).exp().ln_1p();
        }
        loss
    };
    for _ in 0..epochs {
        let (mut ga, mut gb) = (RIDGE * (slope - 1.0 / slope), 0.0);
        let (mut haa, mut hab, mut hbb) = (RIDGE * (1.0 + 1.0 / (slope * slope)), 0.0, 0.0);
        for (&score, &label) in scores.iter().zip(labels) {
            let z = (score - mean) / spread;
            let t = slope.mul_add(z, intercept);
            let p = sigmoid(t);
            let w = p * sigmoid(-t);
            ga += (p - label) * z;
            gb += p - label;
            haa += w * z * z;
            hab += w * z;
            hbb += w;
        }
        if ga.abs().max(gb.abs()) <= 1e-11 {
            break;
        }
        let det = haa * hbb - hab * hab;
        if !det.is_finite() || det <= 0.0 {
            return Err(invalid_input(
                "supervised calibration Hessian is not representable",
            ));
        }
        let da = (hbb * ga - hab * gb) / det;
        let db = (haa * gb - hab * ga) / det;
        if !da.is_finite() || !db.is_finite() {
            return Err(invalid_input(
                "supervised calibration step is not representable",
            ));
        }
        let current = objective(slope, intercept);
        let mut step = learning_rate.min(1.0);
        if da > 0.0 {
            step = step.min(0.5 * slope / da);
        }
        loop {
            let a = slope - step * da;
            let b = intercept - step * db;
            if a == slope && b == intercept {
                return Ok((slope, intercept));
            }
            if a > 0.0 && objective(a, b) <= current {
                slope = a;
                intercept = b;
                break;
            }
            step *= 0.5;
        }
    }
    Ok((slope, intercept))
}

impl Default for ParameterLearner {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            beta: 0.0,
            base_rate: Some(0.5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_sharpens_alpha_for_separable_labels() {
        let mut learner = ParameterLearner::new(0.5, 0.0, None).unwrap();
        let scores: Vec<f64> = (0_usize..40)
            .map(|i| if i.is_multiple_of(2) { 5.0 } else { -5.0 })
            .collect();
        let labels: Vec<f64> = (0_usize..40)
            .map(|i| if i.is_multiple_of(2) { 1.0 } else { 0.0 })
            .collect();
        let alpha_before = learner.alpha();
        learner.fit(&scores, &labels, 0.5, 50).unwrap();
        assert!(
            learner.alpha() > alpha_before,
            "alpha {} -> {}",
            alpha_before,
            learner.alpha()
        );
    }

    #[test]
    fn batch_fit_keeps_unmatched_positives_and_their_observed_prevalence() {
        let scores = [12.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0];
        let labels = [0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 0.0];
        let mut fit = ParameterLearner::default();
        let a = fit.fit_with_options(&scores, &labels).unwrap();
        let mass: f64 = scores.iter().map(|s| fit.probability(*s).unwrap()).sum();
        assert!((mass - 3.0).abs() < 1e-7);
        assert_eq!(a["base_rate"], 3.0 / 7.0);
        let b = ParameterLearner::default()
            .fit_with_options(
                &scores.into_iter().rev().collect::<Vec<_>>(),
                &labels.into_iter().rev().collect::<Vec<_>>(),
            )
            .unwrap();
        for key in a.keys() {
            assert!(
                (a[key] - b[key]).abs() <= 1e-7 * (1.0 + a[key].abs()),
                "{key}"
            );
        }
        assert!(fit.fit_with_options(&scores, &[0.0; 7]).is_err());
        assert_eq!(fit.params(), a);
        ParameterLearner::default().update(12.0, 0.0, 0.1).unwrap();
    }

    #[test]
    fn update_reduces_logistic_loss() {
        let mut learner = ParameterLearner::new(1.0, 0.0, Some(0.5)).unwrap();
        let before = -learner.probability(2.0).unwrap().ln();
        learner.update(2.0, 1.0, 0.1).unwrap();
        let after = -learner.probability(2.0).unwrap().ln();
        assert!(after < before, "loss {before} -> {after}");
    }

    #[test]
    fn invalid_updates_leave_parameters_unchanged() {
        let mut learner = ParameterLearner::default();
        let before = learner.params();
        assert!(learner.update(f64::NAN, 1.0, 0.1).is_err());
        assert_eq!(learner.params(), before);

        assert!(learner.fit(&[1.0, 2.0], &[1.0], 0.1, 1).is_err());
        assert_eq!(learner.params(), before);
    }
}
