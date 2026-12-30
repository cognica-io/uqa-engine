//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn pair() -> [EvidenceLogit; 2] {
    [2.0, -0.5].map(|x| EvidenceLogit::new(x).unwrap())
}

#[test]
fn correlation_alone_never_establishes_a_joint_likelihood_ratio() {
    let input = pair();
    assert_eq!(
        EvidencePool::independent().pool(&input).unwrap(),
        PooledEvidence::LLR(EvidenceLogit::new(1.5).unwrap())
    );
    let exact = EvidencePool::equicorrelated_gaussian(0.5)
        .unwrap()
        .pool(&input)
        .unwrap();
    let empirical = EvidencePool::empirical_correlation(0.5)
        .unwrap()
        .pool(&input)
        .unwrap();
    assert_eq!(exact, PooledEvidence::LLR(EvidenceLogit::new(1.0).unwrap()));
    assert_eq!(empirical, PooledEvidence::Empirical(1.0));
    assert_eq!(
        EvidencePool::empirical_correlation(1.0)
            .unwrap()
            .pool(&input)
            .unwrap()
            .value(),
        0.75
    );
    assert!(EvidencePool::equicorrelated_gaussian(1.0).is_err());
    assert!(EvidencePool::empirical_correlation(f64::NAN).is_err());
}

#[test]
fn joint_gaussian_uses_channel_strengths_and_accepts_negative_weights() {
    let precision = [[4.0 / 3.0, -2.0 / 3.0], [-2.0 / 3.0, 4.0 / 3.0]];
    let equal = EvidencePool::gaussian_precision(&[1.0, 1.0], &precision).unwrap();
    assert!((equal.pool(&pair()).unwrap().value() - 1.0).abs() < 1e-14);
    let unequal = EvidencePool::gaussian_precision(&[1.0, 4.0], &precision).unwrap();
    let joint = unequal.pool(&pair()).unwrap();
    // The precision product gives weights -4/3 and 7/6.
    assert!((joint.value() + 3.25).abs() < 1e-14);
    assert!(unequal.pool(&pair()[..1]).is_err());
}

#[test]
fn general_precision_must_invert_to_a_positive_definite_correlation() {
    for matrix in [
        [[1.0, 0.0], [0.1, 1.0]],
        [[1.0, 1.0], [1.0, 1.0]],
        [[1.0, 2.0], [2.0, 1.0]],
        [[1.0, 0.0], [0.0, 2.0]],
        [[f64::NAN, 0.0], [0.0, 1.0]],
    ] {
        assert!(EvidencePool::gaussian_precision(&[1.0, 1.0], &matrix).is_err());
    }
    let identity = [[1.0, 0.0], [0.0, 1.0]];
    assert!(EvidencePool::gaussian_precision(&[0.0, 1.0], &identity).is_err());
    assert!(EvidencePool::gaussian_precision(&[1.0], &identity).is_err());
    assert!(EvidencePool::gaussian_precision(&[1.0, 1.0], &[vec![1.0], vec![]]).is_err());
}
