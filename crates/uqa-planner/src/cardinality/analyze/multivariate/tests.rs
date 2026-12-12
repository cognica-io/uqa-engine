//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};
use uqa_sql::catalog::collations::C_COLLATION_OID;

fn dimension(attribute: i16, values: &[Value]) -> Dimension<'_> {
    Dimension {
        attribute,
        values,
        collation: C_COLLATION_OID,
    }
}

#[test]
fn null_groups_and_common_frequencies_use_the_full_sample() {
    use Value::{Int, Null};
    let a = [Int(1), Int(1), Int(1), Int(2), Int(2), Int(3), Null, Null];
    let b = [Int(1), Int(1), Int(1), Int(4), Int(4), Int(9), Null, Null];
    let sample = [dimension(2, &a), dimension(3, &b)];
    let result = collect(
        &sample,
        8,
        &StatisticsKind::ALL,
        4,
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    assert_eq!(result.distinct.len(), 1);
    assert_eq!(result.distinct[0].attributes.as_slice(), [2, 3]);
    assert_eq!(result.distinct[0].count, 4.0);
    assert_eq!(result.dependencies.len(), 2);
    assert!(result.dependencies.iter().all(|d| d.degree == 1.0));
    let items = result
        .common
        .iter()
        .map(|group| (&a[group.row], group.frequency, group.base_frequency))
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        vec![
            (&Int(1), 0.375, 0.140_625),
            (&Int(2), 0.25, 0.0625),
            (&Null, 0.25, 0.0625),
            (&Int(3), 0.125, 0.015_625)
        ]
    );
}

#[test]
fn expression_attributes_follow_the_catalog_order_and_count_all_subsets() {
    use Value::{Int, Null};
    let a = [Int(1), Int(1), Int(1), Int(2), Int(2), Int(3), Null, Null];
    let expressions = ["one", "one", "two", "two", "three", "", "one", "two"].map(|s| {
        if s.is_empty() {
            Null
        } else {
            Value::Str(s.to_owned())
        }
    });
    let sums = [Int(2), Int(2), Int(2), Int(6), Int(6), Int(12), Null, Null];
    let sample = [
        dimension(2, &a),
        dimension(-1, &expressions),
        dimension(-2, &sums),
    ];
    let result = collect(
        &sample,
        8,
        &[StatisticsKind::NDistinct, StatisticsKind::MCV],
        3,
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    let counts = result
        .distinct
        .iter()
        .map(|e| (e.attributes.as_slice(), e.count))
        .collect::<Vec<_>>();
    assert_eq!(
        counts,
        vec![
            (&[2, -1][..], 7.0),
            (&[2, -2][..], 4.0),
            (&[-1, -2][..], 7.0),
            (&[2, -1, -2][..], 7.0)
        ]
    );
    assert!(result.dependencies.is_empty());
    assert_eq!(result.common.len(), 3);
    assert_eq!(result.common[0].base_frequency, 0.052_734_375);
    assert_eq!(expressions[result.common[1].row], Value::Str("two".into()));
    assert_eq!(result.common[2].base_frequency, 0.007_812_5);
}

#[test]
fn a_conflicting_group_contributes_no_support_in_that_direction() {
    use Value::{Int, Null};
    let a = [Int(1), Int(1), Int(2), Null, Null];
    let b = [Int(2), Int(1), Int(1), Int(2), Null];
    let sample = [dimension(1, &a), dimension(2, &b)];
    let result = collect(
        &sample,
        5,
        &[StatisticsKind::Dependencies],
        3,
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    assert!(result.distinct.is_empty() && result.common.is_empty());
    assert_eq!(result.dependencies.len(), 2);
    let first = &result.dependencies[0];
    assert_eq!(first.determinants.as_slice(), [1]);
    assert_eq!(first.dependent, 2);
    assert_eq!(first.degree, 1.0 / 5.0);
    assert_eq!(result.dependencies[1].degree, 1.0 / 5.0);
}

#[test]
fn sampling_estimates_distinct_counts_and_excludes_insignificant_groups() {
    let a = [1, 1, 2, 3, 4, 5].map(Value::Int);
    let sample = [dimension(1, &a), dimension(3, &a)];
    let result = collect(
        &sample,
        60,
        &StatisticsKind::ALL,
        10,
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    assert_eq!(result.distinct[0].count, 13.0);
    assert!(result.common.is_empty());
}

#[test]
fn maximum_dimension_count_is_exhaustive_and_each_determinant_is_unique() {
    let values = [Value::Int(1)];
    let sample: Vec<_> = (1..=MAX_DIMENSIONS)
        .map(|i| dimension(i16::try_from(i).unwrap(), &values))
        .collect();
    let result = collect(
        &sample,
        1,
        &StatisticsKind::ALL,
        4,
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap();
    assert_eq!(
        result.distinct.len(),
        (1 << MAX_DIMENSIONS) - 1 - MAX_DIMENSIONS
    );
    let distinct = result
        .dependencies
        .iter()
        .map(|d| (d.determinants.as_slice(), d.dependent))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        distinct.len(),
        MAX_DIMENSIONS * ((1 << (MAX_DIMENSIONS - 1)) - 1)
    );
    assert_eq!(distinct.len(), result.dependencies.len());
}

#[test]
fn failure_and_success_release_all_sample_and_result_reservations() {
    let values: Vec<_> = (0..64).map(Value::Int).collect();
    let sample = [dimension(1, &values), dimension(3, &values)];
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let small = MemoryBudget::new(16);
    let measure = |budget: &MemoryBudget| {
        collect(
            &sample,
            64,
            &StatisticsKind::ALL,
            16,
            None,
            ProductionControl::new(budget, &token, &token),
        )
    };
    assert!(measure(&small).is_err());
    assert_eq!(small.used(), 0);
    let estimates = measure(&budget).unwrap();
    assert!(budget.used() > 0);
    drop(estimates);
    assert_eq!(budget.used(), 0);
    token.cancel();
    assert!(measure(&budget).is_err());
    assert_eq!(budget.used(), 0);
}
