//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact lexical calibration on a replayable population, Procedure 3.14 of
//! *From Scores to Evidence*. Non-matches are one weighted observation at zero.

use crate::{sigmoid, BayesianBM25Params, ScoringError};

mod distribution;
pub use distribution::{
    fit_evidence_count, fit_query_scores, fit_tail_unit_vector_scores, DispersionMode,
    QueryCalibrationFit, QueryCalibrationOptions, QueryCalibrationResult,
};

/// The paper's convention in the absence of an application-supplied count.
pub const DEFAULT_EXPECTED_RELEVANT: f64 = 1.0;

#[derive(Debug, thiserror::Error)]
pub enum QueryCalibrationError<E> {
    #[error("{0}")]
    Read(E),
    #[error("{0}")]
    Invalid(#[from] ScoringError),
}

/// Every replay visits the same complete BM25 support in the same snapshot.
/// The caller may replay a spill file instead of retaining the corpus in RAM.
pub fn fit_query_bm25<E>(
    population: u64,
    expected_relevant: f64,
    mut visit: impl FnMut(&mut dyn FnMut(f64)) -> Result<(), E>,
) -> Result<BayesianBM25Params, QueryCalibrationError<E>> {
    let invalid = |reason: &str| ScoringError::InvalidInput(reason.into());
    if !expected_relevant.is_finite() || expected_relevant <= 0.0 {
        return Err(invalid("expected_relevant must be finite and positive").into());
    }
    // Empty support on an empty relation has no posterior to publish or fuse.
    if population == 0 {
        return Ok(BayesianBM25Params::default());
    }
    let n = population as f64;
    let prior = expected_relevant / n;
    if !(prior > 0.0 && prior < 1.0) {
        return Err(invalid("expected_relevant must be smaller than the reference population and give a representable positive prevalence").into());
    }
    let stats = match_statistics(population, &mut visit)?;
    let root = solve_count(population, expected_relevant, &stats, |emit| {
        visit(&mut |score| {
            if score > 0.0 {
                emit(score);
            }
        })
    })?;
    Ok(BayesianBM25Params {
        alpha: root.alpha,
        beta: root.midpoint,
        base_rate: prior,
        ..BayesianBM25Params::default()
    })
}

struct CountRoot {
    alpha: f64,
    midpoint: f64,
    offset: f64,
}

/// Replay only explicitly represented scores. The remaining population is
/// one zero-valued observation with multiplicity, as in a sparse posting list.
fn solve_count<E>(
    population: u64,
    expected_relevant: f64,
    stats: &MatchStatistics,
    mut visit: impl FnMut(&mut dyn FnMut(f64)) -> Result<(), E>,
) -> Result<CountRoot, QueryCalibrationError<E>> {
    use QueryCalibrationError::Read;
    let n = population as f64;
    let prior = expected_relevant / n;
    let MatchStatistics {
        matches,
        mean,
        min,
        max,
        scale,
    } = *stats;
    let alpha = scale.recip();
    if !(alpha.is_finite() && alpha > 0.0) {
        return Err(
            ScoringError::InvalidInput("score dispersion is not representable".into()).into(),
        );
    }
    let missing = (population - matches) as f64;
    let prior_logit = prior.ln() - (-prior).ln_1p();
    let params = |offset: f64| CountRoot {
        alpha,
        midpoint: offset.mul_add(scale, mean),
        offset: mean.mul_add(alpha, offset),
    };
    if matches == 0 || (matches == population && min == max) {
        return Ok(params(-prior_logit));
    }
    let z = |s: f64| (s - mean) / scale;
    let mut low = z(if missing > 0.0 { 0.0 } else { min }) - prior_logit;
    let mut high = z(max) - prior_logit;
    // Count the minority outcome to retain accuracy when R is close to N.
    let complement = expected_relevant > n / 2.0;
    let target = if complement {
        n - expected_relevant
    } else {
        expected_relevant
    };
    let sign = if complement { -1.0 } else { 1.0 };
    // The dilute intercept is an upper bound for the minority mass. Compute
    // log-sum-exp relative to the strongest document to avoid overflow.
    let peak = if complement {
        -z(if missing > 0.0 { 0.0 } else { min })
    } else {
        z(max)
    };
    let mut exp_sum = if missing > 0.0 {
        missing * (sign * z(0.0) - peak).exp()
    } else {
        0.0
    };
    visit(&mut |score| {
        exp_sum += (sign * z(score) - peak).exp();
    })
    .map_err(Read)?;
    let mut offset = (sign * (peak + exp_sum.ln() - target.ln())).clamp(low, high);
    for _ in 0..128 {
        let p0 = sigmoid(sign * (z(0.0) - offset));
        let mut mass = missing * p0;
        let mut curvature = missing * p0 * (1.0 - p0);
        let mut correction = 0.0;
        visit(&mut |s| {
            let p = sigmoid(sign * (z(s) - offset));
            let y = p - correction;
            let next = mass + y;
            correction = (next - mass) - y;
            mass = next;
            curvature += p * (1.0 - p);
        })
        .map_err(Read)?;
        let residual = sign * (mass - target);
        if residual.abs() <= 1e-12 * target {
            return Ok(params(offset));
        }
        if residual > 0.0 {
            low = offset;
        } else {
            high = offset;
        }
        let step = offset + residual / curvature;
        let middle = f64::midpoint(low, high);
        if middle == low || middle == high {
            return Ok(params(middle));
        }
        offset = if low < step && step < high {
            step
        } else {
            middle
        };
    }
    Err(ScoringError::ArithmeticOverflow("query count intercept did not converge".into()).into())
}

/// Moments of the positive BM25 support in the statement snapshot.
struct MatchStatistics {
    matches: u64,
    mean: f64,
    min: f64,
    max: f64,
    scale: f64,
}

fn match_statistics<E>(
    population: u64,
    visit: &mut impl FnMut(&mut dyn FnMut(f64)) -> Result<(), E>,
) -> Result<MatchStatistics, QueryCalibrationError<E>> {
    let mut scores = Moments::empty();
    let mut valid = true;
    visit(&mut |score| {
        valid &= score.is_finite() && score >= 0.0;
        if score > 0.0 {
            scores.push(score);
        }
    })
    .map_err(QueryCalibrationError::Read)?;
    if !valid || scores.matches > population {
        return Err(ScoringError::InvalidInput(
            "invalid BM25 scores or support larger than the population".into(),
        )
        .into());
    }
    Ok(scores.statistics())
}

struct Moments {
    matches: u64,
    mean: f64,
    squared_deviations: f64,
    min: f64,
    max: f64,
}

impl Moments {
    fn empty() -> Self {
        Self {
            matches: 0,
            mean: 0.0,
            squared_deviations: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }
    fn push(&mut self, s: f64) {
        self.matches += 1;
        let delta = s - self.mean;
        self.mean += delta / self.matches as f64;
        self.squared_deviations += delta * (s - self.mean);
        self.min = self.min.min(s);
        self.max = self.max.max(s);
    }
    fn deviation(&self) -> f64 {
        if self.matches == 0 {
            0.0
        } else {
            (self.squared_deviations / self.matches as f64).sqrt()
        }
    }
    fn statistics(&self) -> MatchStatistics {
        // In the absence of a within-match dispersion, a nonzero common
        // value supplies one score unit and preserves scale equivariance.
        let scale = if self.min < self.max {
            self.deviation()
        } else if self.matches != 0 && self.max != 0.0 {
            self.max.abs()
        } else {
            1.0
        };
        MatchStatistics {
            matches: self.matches,
            mean: self.mean,
            min: self.min,
            max: self.max,
            scale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    fn model(
        scores: &[f64],
        population: u64,
        count: f64,
    ) -> Result<BayesianBM25Params, QueryCalibrationError<Infallible>> {
        fit_query_bm25(population, count, |visit| {
            scores.iter().copied().for_each(visit);
            Ok(())
        })
    }

    #[test]
    fn count_and_matching_scale_are_independent_of_score_units() {
        let scores = [1.0, 2.0, 3.0, 10.0];
        for count in [1e-22, DEFAULT_EXPECTED_RELEVANT, 3.5, 999.99999] {
            let p = model(&scores, 1000, count).unwrap();
            let scaled = model(&scores.map(|s| 8.0 * s), 1000, count).unwrap();
            assert!((p.alpha - 1.0 / 12.5_f64.sqrt()).abs() < 1e-14);
            let mass = 996.0 * p.calibrate_raw_value(0.0)
                + scores
                    .iter()
                    .map(|s| p.calibrate_raw_value(*s))
                    .sum::<f64>();
            assert!((mass - count).abs() <= count * 2e-12, "{count}: {mass}");
            assert_eq!(p.base_rate, count / 1000.0);
            assert!((p.alpha / 8.0 - scaled.alpha).abs() < 1e-14);
            for score in scores {
                assert!(
                    (p.calibrate_raw_value(score) - scaled.calibrate_raw_value(score * 8.0)).abs()
                        < 1e-14
                );
            }
        }
    }

    #[test]
    fn empty_support_ties_and_invalid_population_are_explicit() {
        assert!(model(&[], 0, 1.0).is_ok());
        let empty = model(&[], 17, 2.0).unwrap();
        assert!((empty.calibrate_raw_value(0.0) - 2.0 / 17.0).abs() < 1e-14);
        for n in [4, 100] {
            let p = model(&[8.0; 4], n, 1.0).unwrap();
            assert!(
                (4.0 * p.calibrate_raw_value(8.0) + (n - 4) as f64 * p.calibrate_raw_value(0.0)
                    - 1.0)
                    .abs()
                    < 1e-12
            );
        }
        for count in [-1.0, 0.0, 4.0, 6.0, f64::NAN, f64::INFINITY] {
            assert!(model(&[1.0], 4, count).is_err());
        }
        for scores in [&[-1.0][..], &[f64::NAN], &[f64::INFINITY], &[2.0; 5]] {
            assert!(model(scores, 4, 1.0).is_err());
        }
        assert!(model(&[1.0], 1, 0.5).is_ok());
    }
}
