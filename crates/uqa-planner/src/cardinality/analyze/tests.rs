//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
mod memory;
use std::collections::{BTreeMap, BTreeSet};

fn comparable(value: &Value) -> bool {
    uqa_sql::catalog::is_histogram_comparable_value(value, true)
}

// Streaming-equivalence model matching the collector's distribution rules; independent PostgreSQL 18.6 reference assertions live in separate tests below.
fn reference(values: &[Value], nulls: u64, omitted: u64, mcv_limit: usize) -> ColumnStats {
    let row_count = values.len() as u64 + nulls + omitted;
    let distinct = values.iter().collect::<BTreeSet<_>>().len() as u64 + omitted;
    let mut ordered = values
        .iter()
        .filter(|value| comparable(value))
        .collect::<Vec<_>>();
    ordered.sort();
    let mut counts = BTreeMap::<&Value, u64>::new();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    let mut repeated = counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect::<Vec<_>>();
    repeated.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let mut common = Vec::new();
    let mut frequencies = Vec::new();
    if row_count != 0 {
        for (value, count) in repeated.into_iter().take(mcv_limit) {
            common.push(value.clone());
            frequencies.push(count as f64 / row_count as f64);
        }
    }
    let mcv_set: BTreeSet<&Value> = common.iter().collect();
    let residual: Vec<&Value> = ordered
        .iter()
        .copied()
        .filter(|value| !mcv_set.contains(*value))
        .collect();
    let residual_distinct = residual.iter().copied().collect::<BTreeSet<_>>().len();
    let mut histogram = Vec::new();
    let num_hist = residual_distinct.min(101);
    if residual.len() >= 2 && num_hist >= 2 {
        let bins = num_hist - 1;
        let span = residual.len() - 1;
        for i in 0..num_hist {
            histogram.push(residual[i * span / bins].clone());
        }
    }
    ColumnStats {
        distinct_count: distinct,
        null_count: nulls,
        min_value: ordered.first().map(|value| (*value).clone()),
        max_value: ordered.last().map(|value| (*value).clone()),
        row_count,
        distribution_row_count: None,
        avg_width: None,
        inherited: None,
        pg_stadistinct: None,
        correlation: None,
        histogram,
        mcv_values: common,
        mcv_frequencies: frequencies,
        local_stats: None,
    }
}

fn assert_stats(actual: &ColumnStats, expected: &ColumnStats) {
    assert_eq!(actual.distinct_count, expected.distinct_count);
    assert_eq!(actual.null_count, expected.null_count);
    assert_eq!(actual.row_count, expected.row_count);
    assert_eq!(actual.min_value, expected.min_value);
    assert_eq!(actual.max_value, expected.max_value);
    assert_eq!(actual.histogram, expected.histogram);
    assert_eq!(actual.mcv_values, expected.mcv_values);
    assert_eq!(
        actual
            .mcv_frequencies
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        expected
            .mcv_frequencies
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
    );
}

#[test]
fn sorted_statistics_preserve_complete_population_distributions() {
    let populations = [
        Vec::new(),
        vec![Value::Int(7)],
        vec![Value::List(vec![Value::Int(2)]); 13],
        (0..100).map(|n| Value::Bool(n % 2 == 0)).collect(),
        std::iter::repeat_n(Value::Int(0), 90)
            .chain((1..=10).map(Value::Int))
            .collect(),
        (0..4096).map(|n| Value::Int(n % 173)).collect(),
        (0..1024)
            .map(|n| match n % 5 {
                0 => Value::Bool(n % 2 == 0),
                1 => Value::Int(n % 11),
                2 => Value::Float(if n % 2 == 0 { -0.0 } else { 0.0 }),
                3 => Value::Str(format!("value-{}", n % 37)),
                _ => Value::List(vec![Value::Int(n % 23)]),
            })
            .collect(),
    ];
    for mut values in populations {
        for (nulls, omitted) in [(0, 0), (19, 3)] {
            let expected = reference(&values, nulls, omitted, 10);
            let counts = [ColumnObservationCounts {
                nulls,
                omitted,
                comparable: values.iter().filter(|value| comparable(value)).count() as u64,
                ..ColumnObservationCounts::default()
            }];
            values.sort();
            let make_pass = || values.iter().cloned().map(|value| Ok((0, value)));
            let actual = collect_statistics_with_passes(
                expected.row_count,
                &counts,
                make_pass(),
                || Ok(make_pass()),
                101,
                10,
            )
            .unwrap();
            assert_stats(&actual[0], &expected);
            let budget = uqa_core::memory::MemoryBudget::new(1024 * 1024);
            let token = uqa_core::CancellationToken::new();
            let actual = collect_statistics_with_control_and_passes(
                expected.row_count,
                &counts,
                make_pass(),
                || Ok(make_pass()),
                101,
                10,
                ProductionControl::new(&budget, &token, &token),
            )
            .unwrap();
            assert_stats(&actual[0], &expected);
            assert_eq!(actual.reserved_bytes(), budget.used());
            drop(actual);
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn sorted_statistics_reject_incomplete_and_out_of_order_input() {
    let counts = [ColumnObservationCounts {
        comparable: 2,
        ..ColumnObservationCounts::default()
    }];
    let incomplete = collect_statistics(2, &counts, [Ok((0, Value::Int(1)))], 101, 10);
    assert!(incomplete.unwrap_err().to_string().contains("incomplete"));
    let reversed = collect_statistics(
        2,
        &counts,
        [Ok((0, Value::Int(2))), Ok((0, Value::Int(1)))],
        101,
        10,
    );
    assert!(reversed.unwrap_err().to_string().contains("not ordered"));
}

#[test]
fn sorted_statistics_keep_only_bounded_distribution_outputs() {
    let counts = [ColumnObservationCounts {
        comparable: 65_536,
        ..ColumnObservationCounts::default()
    }];
    let allocated = allocation_counter::measure(|| {
        let stats = collect_statistics(
            65_536,
            &counts,
            (0..65_536).map(|n| Ok((0, Value::Int(n)))),
            101,
            10,
        )
        .unwrap();
        assert_eq!(stats[0].distinct_count, 65_536);
        assert_eq!(stats[0].histogram.len(), 101);
        assert!(stats[0].mcv_values.is_empty());
    });
    assert!(allocated.bytes_max < 128 * 1024, "{allocated:?}");
}

#[test]
fn postgresql_18_histogram_ranks_repeated_bounds_and_width_defaults_match_reference() {
    // PostgreSQL 18.6 reference: 200 zeros + 1..=102 -> MCV={0}, bounds[0]=1, bounds[50]=51, bounds[100]=102, len=101.
    let mut values: Vec<Value> = std::iter::repeat_n(Value::Int(0), 200)
        .chain((1..=102).map(Value::Int))
        .collect();
    values.sort();
    let counts = [ColumnObservationCounts {
        comparable: values.len() as u64,
        total_width: Some(values.len() as u64 * 4),
        fixed_width: Some(4),
        ..ColumnObservationCounts::default()
    }];
    let make_pass = || values.iter().cloned().map(|v| Ok((0, v)));
    let stats = collect_statistics_with_passes(
        values.len() as u64,
        &counts,
        make_pass(),
        || Ok(make_pass()),
        101,
        100,
    )
    .unwrap();
    assert_eq!(stats[0].mcv_values, vec![Value::Int(0)]);
    assert_eq!(stats[0].histogram.len(), 101);
    assert_eq!(stats[0].histogram[0], Value::Int(1));
    assert_eq!(stats[0].histogram[50], Value::Int(51));
    assert_eq!(stats[0].histogram[100], Value::Int(102));

    // PostgreSQL 18.6 reference: 1..=100 x 10 + [201, 201, 201, 202, 203, 203] -> 100 MCVs, histogram={201,201,203}.
    let mut dup_values: Vec<Value> = (1..=100)
        .flat_map(|v| std::iter::repeat_n(Value::Int(v), 10))
        .chain([201, 201, 201, 202, 203, 203].into_iter().map(Value::Int))
        .collect();
    dup_values.sort();
    let dup_counts = [ColumnObservationCounts {
        comparable: dup_values.len() as u64,
        fixed_width: Some(4),
        ..ColumnObservationCounts::default()
    }];
    let make_dup = || dup_values.iter().cloned().map(|v| Ok((0, v)));
    let dup_stats = collect_statistics_with_passes(
        dup_values.len() as u64,
        &dup_counts,
        make_dup(),
        || Ok(make_dup()),
        101,
        100,
    )
    .unwrap();
    assert_eq!(dup_stats[0].mcv_values.len(), 100);
    assert_eq!(
        dup_stats[0].histogram,
        vec![Value::Int(201), Value::Int(201), Value::Int(203)]
    );

    // Ordered numeric (Decimal) values produce histogram bounds.
    let decimals = vec![
        Value::Decimal(uqa_core::DecimalValue::parse("1").unwrap()),
        Value::Decimal(uqa_core::DecimalValue::parse("2").unwrap()),
        Value::Decimal(uqa_core::DecimalValue::parse("3").unwrap()),
    ];
    let dec_counts = [ColumnObservationCounts {
        comparable: 3,
        ..ColumnObservationCounts::default()
    }];
    let dec_stats = collect_statistics(
        3,
        &dec_counts,
        decimals.clone().into_iter().map(|v| Ok((0, v))),
        101,
        100,
    )
    .unwrap();
    assert_eq!(dec_stats[0].histogram, decimals);

    // All-NULL fixed-width column keeps declared width; all-NULL variable-width column uses 0.
    let all_null_counts = [
        ColumnObservationCounts {
            nulls: 5,
            total_width: Some(0),
            fixed_width: Some(4),
            ..ColumnObservationCounts::default()
        },
        ColumnObservationCounts {
            nulls: 5,
            total_width: Some(0),
            ..ColumnObservationCounts::default()
        },
    ];
    let all_null = collect_statistics(5, &all_null_counts, std::iter::empty(), 101, 100).unwrap();
    assert_eq!(all_null[0].avg_width, Some(4));
    assert_eq!(all_null[1].avg_width, Some(0));
}

#[test]
fn postgresql_18_partial_sample_prunes_insignificant_mcvs_while_full_sample_keeps_them() {
    // PostgreSQL 18.6 reference: 30,000-row sample from 60,000-row table with 150 uniform values (200 each) -> 0 MCVs, 101 histogram bounds, stadistinct = 150.
    let mut partial: Vec<Value> = (0..150)
        .flat_map(|v| std::iter::repeat_n(Value::Int(v), 200))
        .collect();
    partial.sort();
    let partial_counts = [ColumnObservationCounts {
        comparable: partial.len() as u64,
        fixed_width: Some(4),
        estimated_population: Some(60_000),
        ..ColumnObservationCounts::default()
    }];
    let make_partial = || partial.iter().cloned().map(|v| Ok((0, v)));
    let partial_stats = collect_statistics_with_passes(
        partial.len() as u64,
        &partial_counts,
        make_partial(),
        || Ok(make_partial()),
        101,
        100,
    )
    .unwrap();
    assert!(partial_stats[0].mcv_values.is_empty());
    assert_eq!(partial_stats[0].histogram.len(), 101);
    assert_eq!(partial_stats[0].pg_stadistinct, Some(150.0));

    // PostgreSQL 18.6 reference: full 1,500-row table with 150 uniform values (10 each) -> 100 MCVs, 50 residual histogram bounds.
    let mut full: Vec<Value> = (0..150)
        .flat_map(|v| std::iter::repeat_n(Value::Int(v), 10))
        .collect();
    full.sort();
    let full_counts = [ColumnObservationCounts {
        comparable: full.len() as u64,
        fixed_width: Some(4),
        estimated_population: Some(full.len() as u64),
        ..ColumnObservationCounts::default()
    }];
    let make_full = || full.iter().cloned().map(|v| Ok((0, v)));
    let full_stats = collect_statistics_with_passes(
        full.len() as u64,
        &full_counts,
        make_full(),
        || Ok(make_full()),
        101,
        100,
    )
    .unwrap();
    assert_eq!(full_stats[0].mcv_values.len(), 100);
    assert_eq!(full_stats[0].histogram.len(), 50);

    // Range selectivity without MCVs still scales by non-null fraction.
    let sparse_values: Vec<Value> = (1..=1000).map(Value::Int).collect();
    let sparse_counts = [ColumnObservationCounts {
        nulls: 9000,
        comparable: 1000,
        fixed_width: Some(4),
        ..ColumnObservationCounts::default()
    }];
    let sparse = collect_statistics(
        10_000,
        &sparse_counts,
        sparse_values.into_iter().map(|v| Ok((0, v))),
        101,
        100,
    )
    .unwrap();
    assert!(sparse[0].mcv_values.is_empty());
    let selectivity = crate::cardinality::ast_helpers::histogram_range_selectivity(
        &sparse[0],
        uqa_sql::ast::BinaryOp::Less,
        &Value::Int(1001),
        false,
    )
    .unwrap();
    assert!(
        (selectivity - 0.1).abs() < 1e-6,
        "expected ~0.1, got {selectivity}"
    );
}
