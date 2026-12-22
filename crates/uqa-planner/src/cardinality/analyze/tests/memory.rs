//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn counts(comparable: u64) -> ColumnObservationCounts {
    ColumnObservationCounts {
        comparable,
        ..ColumnObservationCounts::default()
    }
}

#[test]
fn distribution_rejects_a_large_copy_before_allocating_its_payload() {
    let value = Value::Str("x".repeat(4 * 1024 * 1024));
    let budget = MemoryBudget::new(8192);
    let token = CancellationToken::new();
    let mut result = None;
    let allocation = allocation_counter::measure(|| {
        result = Some(collect_statistics_with_control(
            1,
            &[counts(1)],
            [Ok((0, value))],
            101,
            10,
            ProductionControl::new(&budget, &token, &token),
        ));
    });
    assert_eq!(result.unwrap().unwrap_err().sqlstate(), Some("53200"));
    assert!(allocation.bytes_total < 16 * 1024, "{allocation:?}");
    assert_eq!(budget.used(), 0);
}

#[test]
fn column_scratch_is_admitted_before_consuming_the_population() {
    let budget = MemoryBudget::new(8192);
    let token = CancellationToken::new();
    let mut read = false;
    let population = std::iter::from_fn(|| {
        read = true;
        None
    });
    let error = collect_named_statistics(
        0,
        std::iter::repeat_n(("column", counts(0)), 100_000),
        population,
        101,
        10,
        ProductionControl::new(&budget, &token, &token),
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
    assert!(!read);
    assert_eq!(budget.used(), 0);
}

#[test]
fn interleaved_columns_match_independent_population_statistics() {
    let budget = MemoryBudget::new(1024 * 1024);
    let token = CancellationToken::new();
    let left = (0..128)
        .map(|i| Value::Str(format!("{:04}", i / 3)))
        .collect::<Vec<_>>();
    let right = (0..128)
        .map(|i| Value::List(vec![Value::Int(i / 11)]))
        .collect::<Vec<_>>();
    let expected = [reference(&left, 0, 0, 10), reference(&right, 0, 0, 10)];
    let make_pass = || {
        left.iter()
            .cloned()
            .zip(right.iter().cloned())
            .flat_map(|(left, right)| [Ok((0, left)), Ok((1, right))])
    };
    let mut result = None;
    let allocation = allocation_counter::measure(|| {
        result = Some(
            collect_statistics_with_control_and_passes(
                128,
                &[counts(128), counts(0)],
                make_pass(),
                || Ok(make_pass()),
                101,
                10,
                ProductionControl::new(&budget, &token, &token),
            )
            .unwrap(),
        );
    });
    let result = result.unwrap();
    for (actual, expected) in result.iter().zip(&expected) {
        assert_stats(actual, expected);
    }
    assert_eq!(result.reserved_bytes(), budget.used());
    // The population buffers existed before the measurement and were consumed in it.
    assert!(allocation.bytes_max < 128 * 1024, "{allocation:?}");
    drop(result);
    assert_eq!(budget.used(), 0);
}

#[test]
fn maximum_and_losing_common_values_release_their_individual_leases() {
    let budget = MemoryBudget::new(8 * 1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let first = Value::Str("a".repeat(1024 * 1024));
    let mut distribution = Distribution::new(
        2,
        counts(2),
        super::super::DistributionLimits {
            histogram_values: 2,
            mcv_values: 0,
            order: super::super::ValueOrder::Core,
        },
        control,
    );
    distribution.observe(&first, None).unwrap();
    let original = budget.used();
    distribution.observe(&Value::Str("z".into()), None).unwrap();
    assert!(budget.used() + 1024 * 1024 < original);
    drop(distribution);
    assert_eq!(budget.used(), 0);

    let first = Value::List(vec![Value::Str("a".repeat(1024 * 1024))]);
    let second = Value::List(vec![Value::Str("b".into())]);
    let third = Value::List(vec![Value::Str("c".into())]);
    let mut distribution = Distribution::new(
        6,
        counts(0),
        super::super::DistributionLimits {
            histogram_values: 2,
            mcv_values: 1,
            order: super::super::ValueOrder::Core,
        },
        control,
    );
    for _ in 0..2 {
        distribution.observe(&first, None).unwrap();
    }
    for _ in 0..3 {
        distribution.observe(&second, None).unwrap();
    }
    assert!(budget.used() >= 1024 * 1024);
    distribution.observe(&third, None).unwrap();
    assert!(budget.used() < 8192);
    let output = distribution.finish().unwrap();
    assert_eq!(output.mcv_values, [second]);
    assert_eq!(output.mcv_frequencies, [0.5]);
    assert_eq!(budget.used(), output.reserved_bytes());
    drop(output);
    assert_eq!(budget.used(), 0);
}

#[test]
fn distribution_errors_and_unwind_release_partial_construction() {
    let budget = MemoryBudget::new(1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for values in [
        vec![
            Ok((0, Value::Str("a".repeat(1024)))),
            Err(SQLError::Internal("input error".into())),
        ],
        vec![Ok((0, Value::Int(2))), Ok((0, Value::Int(1)))],
        vec![Ok((0, Value::Int(2))), Ok((1, Value::Int(3)))],
        vec![Ok((0, Value::Int(2)))],
    ] {
        assert!(
            collect_statistics_with_control(2, &[counts(2)], values, 101, 10, control).is_err()
        );
        assert_eq!(budget.used(), 0);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let values = (0..2).map(|i| {
            assert_eq!(i, 0, "test input unwind");
            Ok((0, Value::Str("a".repeat(1024))))
        });
        let _ = collect_statistics_with_control(2, &[counts(2)], values, 101, 10, control);
    }));
    assert!(result.is_err());
    assert_eq!(budget.used(), 0);
}

#[test]
fn distribution_cancellation_observes_both_owners_and_preserves_input_errors() {
    for cancel_original in [false, true] {
        let budget = MemoryBudget::new(1024 * 1024);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let cancel = if cancel_original {
            &original
        } else {
            &invoking
        };
        let control = ProductionControl::new(&budget, &original, &invoking);
        let values = (0..2).map(|i| {
            if i == 1 {
                cancel.cancel();
            }
            Ok((0, Value::Str(format!("{i:01024}"))))
        });
        let error =
            collect_statistics_with_control(2, &[counts(2)], values, 101, 10, control).unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
    let budget = MemoryBudget::new(1024 * 1024);
    let token = CancellationToken::new();
    let values = std::iter::once_with(|| {
        token.cancel();
        Err(SQLError::Internal("original input error".into()))
    });
    let error = collect_statistics_with_control(
        1,
        &[counts(1)],
        values,
        101,
        10,
        ProductionControl::new(&budget, &token, &token),
    )
    .unwrap_err();
    assert!(error.to_string().contains("original input error"));
    assert_eq!(budget.used(), 0);
}

#[test]
fn named_statistics_release_duplicate_outputs_and_retain_only_the_final_generation() {
    let budget = MemoryBudget::new(16 * 1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        output = Some(
            collect_named_statistics(
                1,
                [("value", counts(1)), ("value", counts(1))],
                [
                    Ok((0, Value::Str("a".repeat(1024 * 1024)))),
                    Ok((1, Value::Int(7))),
                ],
                101,
                10,
                control,
            )
            .unwrap(),
        );
    });
    let output = output.unwrap();
    assert_eq!(output.len(), 1);
    assert_eq!(output["value"].min_value, Some(Value::Int(7)));
    assert!(budget.used() < 8192);
    // Arc's two reference counters are explicitly outside the owned payload allowance.
    assert_eq!(
        allocation.bytes_current as usize,
        budget.used() + 2 * size_of::<usize>()
    );
    let pointer = &raw const output["value"];
    let mut readers = None;
    assert_eq!(
        allocation_counter::measure(|| {
            readers = Some([output.clone(), output.clone()]);
        })
        .count_total,
        0
    );
    drop(output);
    let readers = readers.unwrap();
    assert_eq!(&raw const readers[0]["value"], pointer);
    assert!(budget.used() > 0);
    drop(readers);
    assert_eq!(budget.used(), 0);
}

#[test]
fn named_statistics_partial_replacement_preserves_readers_and_parent_admission() {
    let parent = MemoryBudget::new(1024 * 1024);
    let budget = parent.child(1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let before = collect_named_statistics(
        1,
        [("a", counts(1)), ("b", counts(1))],
        [Ok((0, Value::Int(1))), Ok((1, Value::Int(2)))],
        101,
        10,
        control,
    )
    .unwrap();
    let replacement = collect_named_statistics(
        1,
        [("b", counts(1))],
        [Ok((0, Value::Int(7)))],
        101,
        10,
        control,
    )
    .unwrap();
    let used = budget.used();
    let full = parent.reserve(parent.available()).unwrap();
    assert_eq!(
        before
            .with_replacements(&replacement, control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(budget.used(), used);
    drop(full);
    let changed = before.with_replacements(&replacement, control).unwrap();
    assert_eq!(changed["a"].min_value, Some(Value::Int(1)));
    assert_eq!(changed["b"].min_value, Some(Value::Int(7)));
    assert_eq!(before["b"].min_value, Some(Value::Int(2)));
    drop((before, replacement));
    assert!(budget.used() > 0);
    assert_eq!(parent.used(), budget.used());
    drop(changed);
    assert_eq!(parent.used(), 0);
}

#[test]
fn single_pass_mcv_histogram_filtering_keeps_input_reservation_charged_while_copying() {
    fn build_input<'a>(
        items: &[Value],
        control: ProductionControl<'a>,
    ) -> ProductionVec<'a, Value> {
        let mut hist = ProductionVec::new(control);
        for item in items {
            hist.push_produced(control.copy_value(item).unwrap())
                .unwrap();
        }
        hist
    }

    let payload = |prefix: char| Value::Str(format!("{prefix}{}", "x".repeat(4096)));
    let mcv = [payload('a')];
    let items = [payload('a'), payload('b'), payload('c')];

    let input_bytes = {
        let probe = MemoryBudget::new(1024 * 1024);
        let token = CancellationToken::new();
        let hist = build_input(&items, ProductionControl::new(&probe, &token, &token));
        let used = probe.used();
        drop(hist);
        assert_eq!(probe.used(), 0);
        used
    };

    // Budget covers the 3 input strings but less than one additional 4 KiB copied string.
    let tight = MemoryBudget::new(input_bytes + 512);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&tight, &token, &token);
    let hist = build_input(&items, control);
    let Err(error) = distribution::filter_mcv_from_histogram(
        hist,
        &mcv,
        super::super::ValueOrder::Core,
        control,
    ) else {
        panic!("expected tight budget to reject first filtered copy");
    };
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(tight.used(), 0);

    // Budget covers input + 1 copy, still insufficient while input stays live through the 2nd copy.
    let one_copy = MemoryBudget::new(input_bytes + 4096 + 512);
    let control = ProductionControl::new(&one_copy, &token, &token);
    let hist = build_input(&items, control);
    let Err(error) = distribution::filter_mcv_from_histogram(
        hist,
        &mcv,
        super::super::ValueOrder::Core,
        control,
    ) else {
        panic!("expected one-copy budget to reject second filtered copy while input is live");
    };
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(one_copy.used(), 0);

    // Budget covering input + both filtered copies succeeds and releases input reservation afterwards.
    let ample = MemoryBudget::new(input_bytes + 2 * 4096 + 4096);
    let control = ProductionControl::new(&ample, &token, &token);
    let hist = build_input(&items, control);
    let filtered = match distribution::filter_mcv_from_histogram(
        hist,
        &mcv,
        super::super::ValueOrder::Core,
        control,
    ) {
        Ok(vec) => vec.finish().unwrap(),
        Err(error) => panic!("ample budget failed: {error}"),
    };
    assert_eq!(*filtered, vec![payload('b'), payload('c')]);
    assert_eq!(ample.used(), filtered.reserved_bytes());
    drop(filtered);
    assert_eq!(ample.used(), 0);
}
