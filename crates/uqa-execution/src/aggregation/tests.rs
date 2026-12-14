//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::io::{Seek, SeekFrom, Write};
use uqa_core::ArrayValue;

mod argument_types;
mod cleanup;
mod enums;
mod factories;
mod interval;
mod legacy_vectors;
mod mode;
mod ranges;
mod retained;

#[test]
fn selected_aggregate_overload_drives_projection_and_partial_finalization() {
    use super::partial_state::{decode_partial_group, encode_partial_group};
    use uqa_core::memory::ProductionControl;
    use uqa_sql::{ast::FunctionBinding, catalog::builtin_routines::declaration_oid, ColumnType};

    let input = crate::RowSchema::with_types(vec!["n".into()], vec![Some(ColumnType::Integer)]);
    let mut binding = FunctionBinding::builtin_by_name("pg_catalog.count", None);
    binding.argument_types = vec!["integer".into()];
    binding.builtin_oid = Some(
        declaration_oid(
            "pg_catalog.sum",
            &binding.argument_types,
            &ProductionControl::uncontrolled(),
        )
        .unwrap()
        .expect("sum(integer)"),
    );
    let targets = [ScalarExpr::Func {
        name: "max".into(),
        binding: Some(binding),
        args: vec![ScalarExpr::Column("n".into())],
        distinct: false,
        order_by: Vec::new(),
        order_syntax: uqa_sql::ast::FunctionCallSyntax::default(),
        filter: None,
    }];
    let templates = aggregate_accumulator_templates(
        &crate::query::relational::values::test_support::Services,
        &targets,
        &input,
        &[],
    )
    .unwrap();
    assert_eq!(templates[0].operation(), Some(AggregateOperation::Sum));
    let mut states = instantiate_aggregate_accumulators(&templates, 1024).unwrap();
    let projection =
        super::projected_input::ProjectedAggregatePlans::compile(&templates, &targets, &input);
    assert!(projection.all_direct());
    let slots = [crate::ProjectedValueSlot::Field(0)];
    for value in [Value::Int(7), Value::Null, Value::Int(4)] {
        projection
            .observe_direct(
                &mut states,
                &crate::ProjectedRow::new(&input, &slots, &[&value], &[]),
                &input,
                &[],
                None,
            )
            .unwrap();
    }
    let row = encode_partial_group(Vec::new(), states);
    let (_, mut restored) = decode_partial_group(row, &templates, 1024, 0).unwrap();
    assert_eq!(
        current_aggregate_value("max", &restored[0], &[], None).unwrap(),
        Value::Int(11)
    );
    assert_eq!(
        super::finalize::finish_aggregate("max", &mut restored[0], &[], None).unwrap(),
        Value::Int(11)
    );
}

#[test]
fn numeric_extrema_preserve_total_order_and_nan_regardless_of_input_order() {
    for (small, large) in [
        (Value::Float(0.0), Value::Float(f64::NAN)),
        (Value::Float(f64::NEG_INFINITY), Value::Float(f64::INFINITY)),
        (
            Value::Decimal(DecimalValue::parse("0.1").unwrap()),
            Value::Float(0.1),
        ),
        (
            Value::Int(9_223_372_036_854_774_783),
            Value::Float(9_223_372_036_854_774_784_i64 as f64),
        ),
    ] {
        for values in [[&small, &large], [&large, &small]] {
            for (name, expected) in [("min", &small), ("max", &large)] {
                let mut accumulator = AggregateAccumulator::builtin(name);
                for value in values {
                    accumulator.observe(value).unwrap();
                }
                assert_eq!(
                    aggregate_value(name, &accumulator, None).unwrap(),
                    *expected
                );
            }
        }
    }
}

#[test]
fn ordered_aggregates_and_extrema_keep_comparison_limits_during_replay() {
    use crate::aggregation::ordering::AggregateSortKey;
    use crate::relational::SortKeyType;
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    use uqa_sql::ColumnType;

    let collation = uqa_sql::catalog::collations::system_collation_named("vi-x-icu")
        .unwrap()
        .oid;
    let by_accent = [
        "a".to_owned() + &"\u{301}\u{323}".repeat(512),
        "a".to_owned() + &"\u{323}\u{301}".repeat(512),
    ]
    .map(Value::Str);
    for cancelled in [None, Some(false), Some(true)] {
        let budget = MemoryBudget::new(0);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        let template = AggregateAccumulatorTemplate::builtin_with_control(
            Some(super::AggregateOperation::Minimum),
            Some(&ColumnType::Text),
            collation,
            &control,
        );
        let mut min = template.instantiate(1).unwrap();
        min.observe(&by_accent[0]).unwrap();
        let ordered = AggregateAccumulatorTemplate::builtin("array_agg", Some(&ColumnType::Text))
            .with_ordering_types(
                vec![SortKeyType {
                    ty: Some(ColumnType::Text),
                    collation,
                }],
                &control,
            );
        let mut array = ordered.instantiate(1).unwrap();
        for value in &by_accent {
            array
                .observe_with_sort_keys(
                    value,
                    vec![AggregateSortKey::ascending(value.clone())],
                    None,
                )
                .unwrap();
        }
        assert_eq!(array.buffers().values.runs.len(), 2);
        if let Some(original_scope) = cancelled {
            if original_scope {
                original.cancel();
            } else {
                invoking.cancel();
            }
        }
        let expected = if cancelled.is_some() {
            "57014"
        } else {
            "53200"
        };
        assert_eq!(
            min.observe(&by_accent[1]).unwrap_err().sqlstate(),
            Some(expected)
        );
        assert_eq!(
            aggregate_value("array_agg", &array, None)
                .unwrap_err()
                .sqlstate(),
            Some(expected)
        );
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn aggregate_spill_record_reader_rejects_oversized_and_truncated_records() {
    let mut oversized = std::io::Cursor::new(b"12345\n".to_vec());
    let error =
        read_bounded_json_spill_record(&mut oversized, 5, "test aggregate spill row").unwrap_err();
    assert!(error.to_string().contains("exceeds recorded maximum"));

    let mut truncated = std::io::Cursor::new(b"12345".to_vec());
    let error =
        read_bounded_json_spill_record(&mut truncated, 6, "test aggregate spill row").unwrap_err();
    assert!(error.to_string().contains("missing record delimiter"));
}

#[test]
fn streaming_aggregate_does_not_retain_or_spill_inputs() {
    let mut accumulator = AggregateAccumulator::builtin("sum");
    let end = 4097_i64;
    for value in 0..end {
        accumulator.observe(&Value::Int(value)).unwrap();
    }

    assert!(accumulator.buffers().values.rows.is_empty());
    assert!(accumulator.buffers().values.runs.is_empty());
    assert_eq!(
        aggregate_value("sum", &accumulator, None).unwrap(),
        Value::Int(end * (end - 1) / 2)
    );
}

#[test]
fn qualified_streaming_aggregates_keep_the_same_bounded_state() {
    for (name, expected) in [
        ("pg_catalog.count", Value::Int(4097)),
        ("pg_catalog.sum", Value::Int(4096 * 4097 / 2)),
        ("PG_CATALOG.MIN", Value::Int(0)),
        ("pg_catalog.max", Value::Int(4096)),
    ] {
        let mut accumulator = AggregateAccumulator::builtin(name);
        for value in 0..4097 {
            accumulator.observe(&Value::Int(value)).unwrap();
        }
        assert!(accumulator.buffers().values.rows.is_empty(), "{name}");
        assert!(accumulator.buffers().values.runs.is_empty(), "{name}");
        assert_eq!(
            aggregate_value(name, &accumulator, None).unwrap(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn collection_aggregate_still_retains_inputs() {
    let mut accumulator = AggregateAccumulator::builtin("array_agg");
    accumulator.observe(&Value::Int(7)).unwrap();

    assert_eq!(accumulator.count(), 0);
    assert_eq!(accumulator.sum().decimal_sum, None);
    assert_eq!(accumulator.min(), None);
    assert_eq!(accumulator.max(), None);
    assert_eq!(accumulator.buffers().values.rows.len(), 1);
    assert_eq!(
        aggregate_value("array_agg", &accumulator, None).unwrap(),
        Value::Array(ArrayValue::try_new(vec![Value::Int(7)]).expect("one-dimensional array"))
    );
}

#[test]
fn ordered_aggregate_buffers_reject_sequence_overflow_without_appending() {
    let mut builtin = AggregateValueBuffer::new(1024);
    builtin.next_sequence = u64::MAX;
    let error = builtin.push(Value::Int(1), Vec::new(), None).unwrap_err();
    assert!(error.to_string().contains("sequence overflow"));
    assert!(builtin.rows.is_empty());

    let mut registered = RegisteredAggregateBuffer::new(1024);
    registered.next_sequence = u64::MAX;
    let error = registered
        .push(vec![Value::Int(1)], Vec::new(), None)
        .unwrap_err();
    assert!(error.to_string().contains("sequence overflow"));
    assert!(registered.rows.is_empty());
}

#[test]
fn streaming_aggregate_counts_report_overflow() {
    let mut count = AggregateAccumulator::builtin("count");
    count.transition = super::accumulator::Transition::Count(u64::MAX);
    let error = count.observe(&Value::Int(1)).unwrap_err();
    assert!(error.to_string().contains("count overflow"));

    let mut statistics = AggregateAccumulator::builtin("stddev_pop");
    let super::accumulator::Transition::Statistics(state) = &mut statistics.transition else {
        panic!("statistics transition");
    };
    state.count = u64::MAX;
    let error = statistics.observe(&Value::Int(1)).unwrap_err();
    assert!(error.to_string().contains("count overflow"));
}

#[test]
fn tiny_budget_collection_aggregate_spills_and_merge_streams_exact_order() {
    let mut accumulator = AggregateAccumulator::builtin_with_budget("array_agg", 2);
    for value in (0..512_i64).rev() {
        accumulator
            .observe_with_sort_keys(
                &Value::Int(value),
                vec![super::ordering::AggregateSortKey::ascending(Value::Int(
                    value,
                ))],
                None,
            )
            .unwrap();
    }

    assert!(!accumulator.buffers().values.runs.is_empty());
    assert!(accumulator.buffers().values.runs.len() < AGGREGATE_MERGE_FAN_IN);
    assert!(accumulator.buffers().values.memory_bytes <= accumulator.buffers().values.budget_bytes);
    let expected = Value::Array(
        ArrayValue::try_new((0..512_i64).map(Value::Int).collect()).expect("one-dimensional array"),
    );
    assert_eq!(
        aggregate_value("array_agg", &accumulator, None).unwrap(),
        expected
    );
}

fn append_oversized_binary_record(run: &mut JsonSpillRun) {
    let payload_len = run.max_record_bytes + 1 - size_of::<u64>();
    let file = run.file.as_file_mut();
    file.seek(SeekFrom::End(0)).unwrap();
    file.write_all(&(payload_len as u64).to_le_bytes()).unwrap();
    file.write_all(&vec![0; payload_len]).unwrap();
    file.flush().unwrap();
}

#[test]
fn collection_aggregate_rejects_a_spill_record_larger_than_writer_metadata() {
    let mut values = AggregateValueBuffer::new(1);
    values
        .push(
            Value::Int(1),
            vec![super::ordering::AggregateSortKey::ascending(Value::Int(1))],
            None,
        )
        .unwrap();
    append_oversized_binary_record(values.runs.first_mut().unwrap());

    let error = values.input().ordered_values(None).unwrap_err();
    assert!(error.to_string().contains("exceeds recorded maximum"));
}

#[test]
fn distinct_inputs_sort_and_deduplicate_across_memory_and_spill() {
    for budget in [1, 1024] {
        let mut tracker = DistinctTracker::new(budget);
        for value in [
            Value::Int(2),
            Value::Int(1),
            Value::Float(1.0),
            Value::Decimal(DecimalValue::parse("1.00").unwrap()),
        ] {
            tracker.insert(&value, Vec::new(), None).unwrap();
        }
        let mut values = Vec::new();
        tracker
            .for_each(None, |value| {
                values.push(value.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(values, vec![Value::Int(1), Value::Int(2)]);
        assert_eq!(!tracker.values.runs.is_empty(), budget == 1);
    }
}

#[test]
fn distinct_inputs_reject_a_spill_record_larger_than_writer_metadata() {
    let mut tracker = DistinctTracker::new(1);
    tracker
        .insert(&Value::Str("alpha".into()), Vec::new(), None)
        .unwrap();
    append_oversized_binary_record(tracker.values.runs.first_mut().unwrap());
    let error = tracker.for_each(None, |_| Ok(())).unwrap_err();
    assert!(error.to_string().contains("exceeds recorded maximum"));
}

#[test]
fn streaming_aggregate_groups_keep_only_their_active_transition() {
    let integers = [Value::Int(3), Value::Int(7)];
    let booleans = [Value::Bool(true), Value::Bool(false)];
    for (name, inputs, expected) in [
        ("count", &integers, Value::Int(2)),
        ("sum", &integers, Value::Int(10)),
        ("min", &integers, Value::Int(3)),
        ("max", &integers, Value::Int(7)),
        ("bool_and", &booleans, Value::Bool(false)),
        ("bool_or", &booleans, Value::Bool(true)),
    ] {
        let template = AggregateAccumulatorTemplate::builtin(name, None);
        let mut groups = Vec::with_capacity(4096);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..4096 {
                let mut group = template.instantiate(1024).unwrap();
                for value in inputs {
                    group.observe(value).unwrap();
                }
                groups.push(group);
            }
        });
        assert_eq!(allocations.count_total, 0, "{name}");
        let bytes = size_of_val(&groups[0]);
        assert!(bytes <= 128, "{name}: {bytes} bytes per group");
        for group in groups {
            assert_eq!(group.retained_bytes(), bytes, "{name}");
            assert_eq!(
                aggregate_value(name, &group, None).unwrap(),
                expected,
                "{name}"
            );
        }
    }
}

#[test]
fn builtins_only_update_state_used_by_their_finalizer() {
    let mut count = AggregateAccumulator::builtin("count");
    count.observe(&Value::Int(7)).unwrap();
    assert_eq!(count.count(), 1);
    assert_eq!(count.sum().decimal_sum, None);
    assert_eq!(count.min(), None);
    assert_eq!(count.max(), None);

    let mut sum = AggregateAccumulator::builtin("sum");
    sum.observe(&Value::Int(7)).unwrap();
    assert_eq!(sum.count(), 1);
    assert_eq!(sum.sum().integer_sum, 7);
    assert_eq!(sum.sum().decimal_sum, None);
    assert_eq!(sum.min(), None);
    assert_eq!(sum.max(), None);

    let mut min = AggregateAccumulator::builtin("min");
    min.observe(&Value::Int(7)).unwrap();
    assert_eq!(min.count(), 0);
    assert_eq!(min.sum().decimal_sum, None);
    assert_eq!(min.min(), Some(&Value::Int(7)));
    assert_eq!(min.max(), None);

    let mut bool_or = AggregateAccumulator::builtin("bool_or");
    bool_or.observe(&Value::Bool(true)).unwrap();
    assert_eq!(bool_or.count(), 0);
    assert_eq!(bool_or.bool_and(), None);
    assert_eq!(bool_or.bool_or(), Some(true));
}

#[test]
fn statistical_aggregate_uses_constant_exact_numeric_state() {
    let mut accumulator = AggregateAccumulator::builtin("stddev_pop");
    accumulator.observe(&Value::Int(7)).unwrap();

    assert_eq!(accumulator.statistics().count, 1);
    assert_eq!(
        accumulator
            .statistics()
            .origin
            .as_ref()
            .map(DecimalValue::to_sql_string),
        Some("7".into())
    );
    assert_eq!(
        accumulator
            .statistics()
            .sum
            .as_ref()
            .map(DecimalValue::to_sql_string),
        Some("0".into())
    );
    assert_eq!(
        accumulator
            .statistics()
            .sum_squares
            .as_ref()
            .map(DecimalValue::to_sql_string),
        Some("0".into())
    );
    assert_eq!(accumulator.sum().decimal_sum, None);
    assert_eq!(accumulator.min(), None);
    assert_eq!(accumulator.max(), None);
    assert!(accumulator.buffers().values.rows.is_empty());
    assert!(accumulator.buffers().values.runs.is_empty());
}

#[test]
fn numeric_statistical_partial_states_merge_exactly() {
    let mut left = AggregateAccumulator::builtin("var_pop");
    left.observe(&Value::Int(1)).unwrap();
    let mut right = AggregateAccumulator::builtin("var_pop");
    right.observe(&Value::Int(2)).unwrap();
    right.observe(&Value::Int(3)).unwrap();

    super::partial_state::merge_accumulators(&mut left, right, None).unwrap();
    let Value::Decimal(variance) = aggregate_value("var_pop", &left, None).unwrap() else {
        panic!("integer var_pop must return numeric");
    };
    assert_eq!(variance.to_sql_string(), "0.66666666666666666667");
}

#[test]
fn numeric_statistical_states_center_values_before_squaring_and_merging() {
    let huge = DecimalValue::parse("1e70000").unwrap();
    let adjacent = huge
        .checked_add(&DecimalValue::from_i64(1))
        .expect("adjacent numeric remains in PostgreSQL's range");

    let mut equal = AggregateAccumulator::builtin("var_pop");
    equal.observe(&Value::Decimal(huge.clone())).unwrap();
    equal.observe(&Value::Decimal(huge.clone())).unwrap();
    assert_eq!(
        aggregate_value("var_pop", &equal, None).unwrap(),
        Value::Decimal(DecimalValue::from_i64(0))
    );

    let mut left = AggregateAccumulator::builtin("var_pop");
    left.observe(&Value::Decimal(huge)).unwrap();
    let mut right = AggregateAccumulator::builtin("var_pop");
    right.observe(&Value::Decimal(adjacent)).unwrap();
    super::partial_state::merge_accumulators(&mut left, right, None).unwrap();
    let Value::Decimal(variance) = aggregate_value("var_pop", &left, None).unwrap() else {
        panic!("numeric var_pop must return numeric");
    };
    assert_eq!(variance.to_sql_string(), "0.25000000000000000000");
}

#[test]
fn exact_statistical_zero_and_special_results_match_postgresql() {
    let mut zero = AggregateAccumulator::builtin("var_pop");
    zero.observe(&Value::Int(1)).unwrap();
    zero.observe(&Value::Int(1)).unwrap();
    assert_eq!(
        aggregate_value("var_pop", &zero, None).unwrap(),
        Value::Decimal(DecimalValue::from_i64(0))
    );
    assert_eq!(
        aggregate_value("stddev_pop", &zero, None).unwrap(),
        Value::Decimal(DecimalValue::from_i64(0))
    );

    let mut special = AggregateAccumulator::builtin("stddev_pop");
    special
        .observe(&Value::Decimal(DecimalValue::parse("Infinity").unwrap()))
        .unwrap();
    special.observe(&Value::Int(1)).unwrap();
    assert_eq!(
        aggregate_value("stddev_pop", &special, None).unwrap(),
        Value::Decimal(DecimalValue::parse("NaN").unwrap())
    );

    let huge = DecimalValue::parse("1e100000").unwrap();
    special.observe(&Value::Decimal(huge.clone())).unwrap();
    assert_eq!(
        aggregate_value("var_pop", &special, None).unwrap(),
        Value::Decimal(DecimalValue::parse("NaN").unwrap())
    );

    let mut finite = AggregateAccumulator::builtin("var_pop");
    finite.observe(&Value::Decimal(huge)).unwrap();
    super::partial_state::merge_accumulators(&mut special, finite, None).unwrap();
    assert_eq!(
        aggregate_value("var_pop", &special, None).unwrap(),
        Value::Decimal(DecimalValue::parse("NaN").unwrap())
    );
}

#[test]
fn exact_statistical_underflow_preserves_postgresql_result_scale() {
    let mut accumulator = AggregateAccumulator::builtin("var_pop");
    accumulator
        .observe(&Value::Decimal(DecimalValue::from_i64(0)))
        .unwrap();
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("1e-10000").unwrap()))
        .unwrap();

    let Value::Decimal(variance) = aggregate_value("var_pop", &accumulator, None).unwrap() else {
        panic!("numeric var_pop must return numeric");
    };
    assert!(variance.is_zero());
    assert_eq!(variance.display_scale(), Some(1_000));
}

#[test]
fn mixed_statistical_partial_states_merge_stable_moments() {
    let mut exact = AggregateAccumulator::builtin("var_pop");
    exact.observe(&Value::Int(1)).unwrap();
    let mut floating = AggregateAccumulator::builtin("var_pop");
    floating.observe(&Value::Float(2.0)).unwrap();

    super::partial_state::merge_accumulators(&mut exact, floating, None).unwrap();
    assert_eq!(
        aggregate_value("var_pop", &exact, None).unwrap(),
        Value::Float(0.25)
    );
}

#[test]
fn exact_to_float_statistics_transition_avoids_raw_moment_cancellation() {
    let mut accumulator = AggregateAccumulator::builtin("var_pop");
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("100000000").unwrap()))
        .unwrap();
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("100000001").unwrap()))
        .unwrap();
    accumulator.observe(&Value::Float(100_000_002.0)).unwrap();

    let Value::Float(variance) = aggregate_value("var_pop", &accumulator, None).unwrap() else {
        panic!("mixed numeric var_pop must return double precision");
    };
    assert!((variance - (2.0 / 3.0)).abs() < f64::EPSILON);
}

#[test]
fn integer_sum_stays_exact_beyond_float_precision() {
    let mut accumulator = AggregateAccumulator::builtin("sum");
    accumulator
        .observe(&Value::Int(9_007_199_254_740_992))
        .unwrap();
    accumulator.observe(&Value::Int(1)).unwrap();

    assert_eq!(
        aggregate_value("sum", &accumulator, None).unwrap(),
        Value::Int(9_007_199_254_740_993)
    );
    assert_eq!(accumulator.sum().decimal_sum, None);
}

#[test]
fn integer_average_returns_numeric_until_mixed_with_float() {
    let mut integers = AggregateAccumulator::builtin("avg");
    integers.observe(&Value::Int(2)).unwrap();
    integers.observe(&Value::Int(3)).unwrap();
    assert_eq!(integers.sum().sum, 0.0);
    assert_eq!(
        aggregate_value("avg", &integers, None).unwrap(),
        Value::Decimal(DecimalValue::parse("2.5000000000000000").unwrap())
    );

    integers.observe(&Value::Float(1.5)).unwrap();
    assert_eq!(integers.sum().sum, 6.5);
    assert_eq!(
        aggregate_value("avg", &integers, None).unwrap(),
        Value::Float(6.5 / 3.0)
    );
}

#[test]
fn decimal_sum_absorbs_integers_observed_before_and_after_it() {
    let mut accumulator = AggregateAccumulator::builtin("sum");
    accumulator.observe(&Value::Int(2)).unwrap();
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("0.5").unwrap()))
        .unwrap();
    accumulator.observe(&Value::Int(3)).unwrap();

    assert_eq!(
        aggregate_value("sum", &accumulator, None).unwrap(),
        Value::Decimal(DecimalValue::parse("5.5").unwrap())
    );
    assert_eq!(accumulator.sum().sum, 0.0);
}

#[test]
fn decimal_sum_is_converted_to_float_only_when_a_float_is_observed() {
    let mut accumulator = AggregateAccumulator::builtin("sum");
    accumulator.observe(&Value::Int(2)).unwrap();
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("0.5").unwrap()))
        .unwrap();
    accumulator.observe(&Value::Int(3)).unwrap();
    assert_eq!(accumulator.sum().sum, 0.0);

    accumulator.observe(&Value::Float(1.25)).unwrap();
    assert_eq!(accumulator.sum().sum, 6.75);
    accumulator
        .observe(&Value::Decimal(DecimalValue::parse("0.25").unwrap()))
        .unwrap();
    accumulator.observe(&Value::Int(1)).unwrap();

    assert_eq!(
        aggregate_value("sum", &accumulator, None).unwrap(),
        Value::Float(8.0)
    );
}

#[test]
fn aggregate_finalizers_report_integer_width_overflow() {
    let mut count = AggregateAccumulator::builtin("count");
    count.transition = super::accumulator::Transition::Count(i64::MAX as u64 + 1);
    assert!(aggregate_value("count", &count, None)
        .unwrap_err()
        .to_string()
        .contains("exceeds BIGINT"));

    let mut sum = AggregateAccumulator::builtin("sum");
    let super::accumulator::Transition::Sum(state) = &mut sum.transition else {
        panic!("sum transition");
    };
    state.count = 1;
    state.integer_sum = i128::from(i64::MAX) + 1;
    assert!(aggregate_value("sum", &sum, None)
        .unwrap_err()
        .to_string()
        .contains("exceeds BIGINT"));
}

#[test]
fn percentile_fraction_rejects_missing_and_out_of_range_values() {
    for (value, expected) in [(Value::Float(0.5), 0.5), (Value::Int(1), 1.0)] {
        let argument = ScalarExpr::TypedLiteral {
            collation_oid: None,
            composite_source: None,
            value,
            ty: "double precision".into(),
            bound_type: Some(uqa_sql::ColumnType::DoublePrecision),
            parameter_index: Some(1),
        };
        assert_eq!(percentile_fraction(&[argument]).unwrap(), expected);
    }

    assert!(percentile_fraction(&[]).is_err());
    for fraction in [-0.1, 1.1, f64::NAN] {
        assert!(percentile_fraction(&[ScalarExpr::Literal(Value::Float(fraction))]).is_err());
    }
    assert_eq!(
        percentile_fraction(&[ScalarExpr::Literal(Value::Float(0.25))]).unwrap(),
        0.25
    );
}
