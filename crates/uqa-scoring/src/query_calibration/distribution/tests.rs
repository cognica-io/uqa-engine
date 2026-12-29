//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn finite(result: QueryCalibrationResult) -> QueryCalibrationFit {
    let QueryCalibrationResult::Ok(fit) = result else {
        panic!("expected an interior solution, got {result:?}")
    };
    fit
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-10 * expected.abs().max(1.0),
        "{actual} versus {expected}"
    );
}

#[test]
fn score_units_and_implicit_zero_multiplicity_do_not_change_posteriors() {
    let values = [9.0, 3.0, 4.0, 16.0, 0.0, 10.0, 6.0];
    let population = 29;
    for dispersion in [
        DispersionMode::FullMatched,
        DispersionMode::UpperHalf,
        DispersionMode::UpperHalfAndPopulation,
        DispersionMode::TailExcess { k: 4 },
    ] {
        for count in [1e-6, 1.25, 15.0, 20.2] {
            let options = QueryCalibrationOptions {
                dispersion,
                omega_col: 0.7,
                slope: 1.3,
                ..Default::default()
            };
            let fit = finite(fit_query_scores(&values, population, count, options).unwrap());
            let scaled = finite(
                fit_query_scores(&values.map(|score| score * 4.0), population, count, options)
                    .unwrap(),
            );
            close(fit.c_q, scaled.c_q);
            close(fit.alpha, scaled.alpha * 4.0);
            close(fit.beta * 4.0, scaled.beta);
            close(fit.posterior(fit.beta), count / population as f64);
            close(fit.evidence(fit.beta), 0.0);
            close(fit.evidence(0.0), fit.e_null);
            let mut mass = (population as usize - values.len()) as f64 * fit.posterior(0.0);
            for score in values {
                let probability = fit.posterior(score);
                assert!(probability <= options.omega_col);
                close(probability, scaled.posterior(4.0 * score));
                mass += probability;
            }
            close(mass, count);
        }
    }
}

#[test]
fn ordinary_fit_uses_the_same_count_solver_as_a_replayed_posting_list() {
    use super::super::fit_query_bm25;
    let values = [0.0, 4.0, 1.0, 2.0, 7.0];
    let sparse = fit_query_bm25(25, 3.0, |emit| {
        values.into_iter().for_each(emit);
        Ok::<_, Infallible>(())
    })
    .unwrap();
    let fit =
        finite(fit_query_scores(&values, 25, 3.0, QueryCalibrationOptions::default()).unwrap());
    close(fit.alpha, sparse.alpha);
    close(fit.c_q, sparse.alpha * sparse.beta);
    for score in values {
        close(sparse.calibrate_raw_value(score), fit.posterior(score));
    }
}

#[test]
fn count_and_log_slope_derivatives_match_central_differences() {
    let scores = [0.25, 1.0, 3.0, 7.0, 4.0];
    let estimate = |count, eta: f64| {
        finite(
            fit_query_scores(
                &scores,
                13,
                count,
                QueryCalibrationOptions {
                    omega_col: 0.65,
                    slope: eta.exp(),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
    };
    let h = 1e-5;
    let model = estimate(2.2, 0.2);
    let dc = (estimate(2.2 + h, 0.2).c_q - estimate(2.2 - h, 0.2).c_q) / (2.0 * h);
    let de = (estimate(2.2, 0.2 + h).c_q - estimate(2.2, 0.2 - h).c_q) / (2.0 * h);
    assert!((model.dc_d_rq - dc).abs() < 1e-7);
    assert!((model.dc_d_eta - de).abs() < 1e-7);
    let gap = finite(fit_evidence_count(&[-200.0, 200.0], 1.0, 1.0, 1e-5).unwrap());
    assert!(gap.count_variance < 1e-5);
    close(gap.dc_d_rq, -1e5);
    assert!(gap.dc_d_eta.is_finite());
    close(gap.posterior(-200.0) + gap.posterior(200.0), 1.0);
}

#[test]
fn tail_units_rank_signed_similarities_without_reordering_input() {
    let scores = [0.5, 0.0, -0.8, 0.75, 0.25];
    let fit = finite(fit_tail_unit_vector_scores(&scores, 3, 1.5, 1.1, 0.9, 1e-10).unwrap());
    close(fit.alpha, 1.5 / 0.375);
    let mut sorted = scores;
    sorted.sort_by(f64::total_cmp);
    for pair in sorted.windows(2) {
        assert!(fit.posterior(pair[0]) < fit.posterior(pair[1]));
    }
    close(scores.iter().map(|&s| fit.posterior(s)).sum(), 1.1);
    assert!(fit.evidence(1e6).is_finite());
    assert!(fit.evidence(-1e6).is_finite());
    for (samples, k) in [
        (&[1.0, 1.0][..], 2),
        (&[1.0, 0.0], 3),
        (&[1.0, -1.01], 2),
        (&[0.0, f64::NAN], 2),
    ] {
        assert!(fit_tail_unit_vector_scores(samples, k, 1.0, 1.0, 1.0, 1e-10).is_err());
    }
}

#[test]
fn boundaries_do_not_fabricate_a_finite_intercept() {
    let options = QueryCalibrationOptions {
        omega_col: 0.5,
        ..Default::default()
    };
    let estimate = |n, count| fit_query_scores(&[], n, count, options).unwrap();
    assert_eq!(estimate(0, 1.0), QueryCalibrationResult::EmptyScope);
    assert_eq!(estimate(3, 0.0), QueryCalibrationResult::ZeroCount);
    assert_eq!(
        estimate(1, 0.5),
        QueryCalibrationResult::SingletonExact { probability: 0.5 }
    );
    assert_eq!(estimate(1, 0.25).posterior(1.0), Some(0.25));
    assert_eq!(estimate(1, 0.6), QueryCalibrationResult::InfeasibleCount);
    assert_eq!(estimate(3, 1.5), QueryCalibrationResult::InfeasibleCount);
    close(finite(estimate(4, 1.0)).posterior(0.0), 0.25);
    for ceiling in [0.0, -1.0, 1.01, f64::NAN] {
        assert!(fit_query_scores(
            &[1.0],
            4,
            1.0,
            QueryCalibrationOptions {
                omega_col: ceiling,
                ..options
            }
        )
        .is_err());
    }
}
