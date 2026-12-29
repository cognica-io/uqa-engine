//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query calibration on sparse lexical scores, dense similarities and pooled evidence.

use super::{solve_count, Moments, QueryCalibrationError};
use crate::{sigmoid, ScoringError, ScoringResult};
use std::convert::Infallible;

/// Units for the slope of a query's raw lexical scores.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispersionMode {
    /// Standard deviation of the highest half of positive scores, rounding the count up.
    UpperHalf,
    /// Population standard deviation of all positive scores.
    FullMatched,
    /// Use the larger of the upper-half deviation and that of the whole population, including zeros.
    UpperHalfAndPopulation,
    /// Mean excess of the best `k - 1` scores over the score at rank `k`.
    TailExcess { k: usize },
}

/// Options for a count-constrained sigmoid. The slope is measured in units
/// of the chosen dispersion. The variance floor only affects derivatives.
#[derive(Debug, Clone, Copy)]
pub struct QueryCalibrationOptions {
    pub dispersion: DispersionMode,
    pub slope: f64,
    pub omega_col: f64,
    pub eps_v: f64,
}

impl Default for QueryCalibrationOptions {
    fn default() -> Self {
        Self {
            dispersion: DispersionMode::FullMatched,
            slope: 1.0,
            omega_col: 1.0,
            eps_v: f64::EPSILON,
        }
    }
}

/// A finite solution exists only in the interior of the attainable count interval.
/// A singleton has a known probability without an identifiable slope.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QueryCalibrationResult {
    Ok(QueryCalibrationFit),
    EmptyScope,
    ZeroCount,
    InfeasibleCount,
    SingletonExact { probability: f64 },
}

/// A calibrated model for one complete population. The model is
/// `p(s) = omega_col * sigmoid(alpha * s - c_q)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueryCalibrationFit {
    /// Raw-score slope.
    pub alpha: f64,
    /// Score with posterior equal to the collection prevalence.
    pub beta: f64,
    /// Offset subtracted from the raw logit.
    pub c_q: f64,
    /// Log likelihood ratio of a nonmatch at score zero.
    pub e_null: f64,
    /// Sum of latent Bernoulli variances, before applying the derivative floor.
    pub count_variance: f64,
    /// Offset derivative with respect to the requested relevance count.
    pub dc_d_rq: f64,
    /// Offset derivative with respect to log slope, holding score units fixed.
    pub dc_d_eta: f64,
    pub omega_col: f64,
    prior_logit: f64,
}

fn posterior_logit(t: f64, ceiling: f64) -> f64 {
    if ceiling == 1.0 {
        t
    } else if t >= 0.0 {
        ceiling.ln() - ((1.0 - ceiling) + (-t).exp()).ln()
    } else {
        ceiling.ln() + t - ((1.0 - ceiling) * t.exp()).ln_1p()
    }
}

impl QueryCalibrationFit {
    #[must_use]
    pub fn posterior(&self, score: f64) -> f64 {
        self.omega_col * sigmoid(self.alpha.mul_add(score, -self.c_q))
    }

    /// Compute the log odds relative to the prior without rounding a
    /// near-certain posterior to one or clipping low-probability evidence.
    #[must_use]
    pub fn evidence(&self, score: f64) -> f64 {
        let t = self.alpha.mul_add(score, -self.c_q);
        posterior_logit(t, self.omega_col) - self.prior_logit
    }
}

impl QueryCalibrationResult {
    #[must_use]
    pub fn posterior(&self, score: f64) -> Option<f64> {
        match self {
            Self::Ok(fit) => Some(fit.posterior(score)),
            Self::ZeroCount => Some(0.0),
            Self::SingletonExact { probability } => Some(*probability),
            Self::EmptyScope | Self::InfeasibleCount => None,
        }
    }
}

/// Fit lexical scores. Omitted documents and explicit zeros are nonmatches.
pub fn fit_query_scores(
    scores: &[f64],
    population: u64,
    expected_relevant: f64,
    options: QueryCalibrationOptions,
) -> ScoringResult<QueryCalibrationResult> {
    if scores.iter().any(|s| *s < 0.0) {
        return Err(invalid("lexical scores cannot be negative"));
    }
    fit(
        scores,
        population,
        expected_relevant,
        options,
        Domain::Lexical,
    )
}

/// Calibrate the complete cosine population at slope `vartheta / m_q`.
/// Negative and zero similarities are real observations.
pub fn fit_tail_unit_vector_scores(
    similarities: &[f64],
    k: usize,
    vartheta: f64,
    expected_relevant: f64,
    omega_col: f64,
    eps_v: f64,
) -> ScoringResult<QueryCalibrationResult> {
    if similarities.iter().any(|s| !(-1.0..=1.0).contains(s)) {
        return Err(invalid("cosine similarities must lie in [-1, 1]"));
    }
    fit(
        similarities,
        similarities.len() as u64,
        expected_relevant,
        QueryCalibrationOptions {
            dispersion: DispersionMode::TailExcess { k },
            slope: vartheta,
            omega_col,
            eps_v,
        },
        Domain::Dense,
    )
}

/// Refit only the offset of pooled log evidence. This preserves its order
/// and the original evidence units.
pub fn fit_evidence_count(
    evidence: &[f64],
    expected_relevant: f64,
    omega_col: f64,
    eps_v: f64,
) -> ScoringResult<QueryCalibrationResult> {
    fit(
        evidence,
        evidence.len() as u64,
        expected_relevant,
        QueryCalibrationOptions {
            omega_col,
            eps_v,
            ..Default::default()
        },
        Domain::Evidence,
    )
}

fn invalid(message: &str) -> ScoringError {
    ScoringError::InvalidInput(message.into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Domain {
    Lexical,
    Dense,
    Evidence,
}

fn fit(
    scores: &[f64],
    population: u64,
    count: f64,
    options: QueryCalibrationOptions,
    domain: Domain,
) -> ScoringResult<QueryCalibrationResult> {
    let QueryCalibrationOptions {
        dispersion,
        slope,
        omega_col,
        eps_v,
    } = options;
    if !(omega_col > 0.0
        && omega_col <= 1.0
        && slope > 0.0
        && slope.is_finite()
        && eps_v > 0.0
        && eps_v.is_finite())
    {
        return Err(invalid(
            "finite positive slope and variance floor and a ceiling in (0, 1] are required",
        ));
    }
    if !count.is_finite()
        || scores.len() as u64 > population
        || scores.iter().any(|s| !s.is_finite())
    {
        return Err(invalid(
            "count and scores must be finite and support must fit the population",
        ));
    }
    if population == 0 {
        return Ok(QueryCalibrationResult::EmptyScope);
    }
    if count == 0.0 {
        return Ok(QueryCalibrationResult::ZeroCount);
    }
    if population == 1 && count > 0.0 && count <= omega_col {
        return Ok(QueryCalibrationResult::SingletonExact { probability: count });
    }
    let n = population as f64;
    let target = count / omega_col;
    if count < 0.0 || count >= omega_col * n || target >= n {
        return Ok(QueryCalibrationResult::InfeasibleCount);
    }
    let prior = count / n;
    if prior == 0.0 || prior >= omega_col || target / n == 0.0 {
        return Err(invalid("requested prevalence is not representable"));
    }
    let samples = || {
        scores
            .iter()
            .copied()
            .filter(|s| domain != Domain::Lexical || *s != 0.0)
    };
    let mut moments = Moments::empty();
    samples().for_each(|s| moments.push(s));
    let mut stats = moments.statistics();
    let unit = if domain == Domain::Evidence {
        1.0
    } else {
        score_unit(dispersion, &moments, population, samples())?
    };
    stats.scale = unit / slope;
    let root = solve_count(population, target, &stats, |emit| {
        samples().for_each(emit);
        Ok::<_, Infallible>(())
    })
    .map_err(|error| match error {
        QueryCalibrationError::Invalid(error) => error,
        QueryCalibrationError::Read(never) => match never {},
    })?;
    describe_fit(
        &root,
        samples(),
        population - moments.matches,
        prior,
        omega_col,
        eps_v,
    )
}

fn describe_fit(
    root: &super::CountRoot,
    samples: impl Iterator<Item = f64>,
    missing: u64,
    prior: f64,
    omega_col: f64,
    eps_v: f64,
) -> ScoringResult<QueryCalibrationResult> {
    let alpha = root.alpha;
    let c_q = root.offset;
    let variance_at = |z: f64| sigmoid(z) * sigmoid(-z);
    let mut variance = missing as f64 * variance_at(-c_q);
    let mut weighted = 0.0;
    for score in samples {
        let v = variance_at(alpha.mul_add(score, -c_q));
        variance += v;
        weighted += v * score;
    }
    let denominator = variance.max(eps_v);
    let prior_logit = prior.ln() - (-prior).ln_1p();
    let beta = (c_q + (prior.ln() - (omega_col - prior).ln())) / alpha;
    let model = QueryCalibrationFit {
        alpha,
        beta,
        c_q,
        e_null: posterior_logit(-c_q, omega_col) - prior_logit,
        count_variance: variance,
        dc_d_rq: -1.0 / (omega_col * denominator),
        dc_d_eta: alpha * (weighted / denominator),
        omega_col,
        prior_logit,
    };
    if [
        alpha,
        beta,
        c_q,
        model.e_null,
        variance,
        model.dc_d_rq,
        model.dc_d_eta,
    ]
    .iter()
    .any(|v| !v.is_finite())
    {
        return Err(ScoringError::ArithmeticOverflow(
            "unrepresentable calibrated query".into(),
        ));
    }
    Ok(QueryCalibrationResult::Ok(model))
}

fn score_unit(
    mode: DispersionMode,
    all: &Moments,
    population: u64,
    samples: impl Iterator<Item = f64>,
) -> ScoringResult<f64> {
    let fallback = all.statistics().scale;
    if mode == DispersionMode::FullMatched {
        return Ok(fallback);
    }
    let mut values: Vec<_> = samples.collect();
    let n = values.len();
    let order = |a: &f64, b: &f64| b.total_cmp(a);
    if let DispersionMode::TailExcess { k } = mode {
        if k < 2 || k > n {
            return Err(invalid(
                "tail rank must be between two and the number of observed scores",
            ));
        }
        let (above, threshold, _) = values.select_nth_unstable_by(k - 1, order);
        let excess = above.iter().map(|s| s - *threshold).sum::<f64>() / (k - 1) as f64;
        if excess == 0.0 {
            return Err(invalid("a tied tail has no positive mean excess"));
        }
        return Ok(excess);
    }
    if n == 0 {
        return Ok(fallback);
    }
    let end = n.div_ceil(2);
    values.select_nth_unstable_by(end - 1, order);
    let mut upper = Moments::empty();
    for &score in &values[..end] {
        upper.push(score);
    }
    let mut unit = upper.deviation();
    if mode == DispersionMode::UpperHalfAndPopulation {
        let fraction = all.matches as f64 / population as f64;
        let zeros = (population - all.matches) as f64 / population as f64;
        let dispersion = all.deviation().hypot(all.mean * zeros.sqrt()) * fraction.sqrt();
        unit = unit.max(dispersion);
    }
    Ok(if unit == 0.0 { fallback } else { unit })
}

#[cfg(test)]
mod tests;
