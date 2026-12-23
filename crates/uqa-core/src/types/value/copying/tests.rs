//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{memory::MemoryError, DecimalValue, TemporalValue};

mod input;
mod retirement;

fn values() -> Vec<Value> {
    vec![
        Value::Null,
        Value::Void,
        Value::Bool(true),
        Value::Int(i64::MIN),
        Value::Float(-0.0),
        Value::Str("한글🙂\0".repeat(2000)),
        Value::FixedChar("padded  ".into()),
        Value::Json(" {\"b\":2, \"a\":1} ".into()),
        Value::JsonB("{\"a\":1,\"b\":2}".into()),
        Value::Bytes(vec![0, 1, 127, 128, 255]),
        Value::Temporal(TemporalValue::TimeTz {
            micros: 42,
            offset_seconds: -19800,
        }),
        Value::Decimal(DecimalValue::parse("-12345678901234567890.00100").unwrap()),
        Value::Decimal(DecimalValue::parse("NaN").unwrap()),
        Value::Decimal(DecimalValue::parse("Infinity").unwrap()),
        Value::Array(
            ArrayValue::with_lower_bounds(
                vec![
                    Value::List(vec![Value::Int(1), Value::Null]),
                    Value::List(vec![Value::Int(2), Value::Int(3)]),
                ],
                vec![-3, 9],
            )
            .unwrap(),
        ),
        Value::Array(ArrayValue::try_new(Vec::new()).unwrap()),
        Value::List(vec![
            Value::Bytes(vec![3; 8193]),
            Value::Row(vec![Value::Void].into()),
        ]),
        Value::Row(vec![Value::Int(7), Value::Null].into()),
        Value::Record(
            vec![
                ("duplicate".into(), Value::Int(1)),
                ("duplicate".into(), Value::Str("second".into())),
            ]
            .into(),
        ),
        Value::Map(
            [(
                "nested".into(),
                Value::Record(vec![("field".into(), Value::Row(vec![Value::Null].into()))].into()),
            )]
            .into(),
        ),
        Value::List(Vec::new()),
        Value::Row(Vec::new().into()),
        Value::Record(Vec::new().into()),
        Value::Map(BTreeMap::new()),
    ]
}

#[test]
fn owned_copies_preserve_all_value_variants_and_only_retain_destination_payloads() {
    let budget = MemoryBudget::new(1 << 22);
    let cancellation = CancellationToken::new();
    for value in values() {
        let copied = value.clone_budgeted(&budget, &cancellation).unwrap();
        assert_eq!(*copied, value);
        assert_eq!(
            std::mem::discriminant(&*copied),
            std::mem::discriminant(&value)
        );
        assert_eq!(
            copied.reserved_bytes(),
            copied
                .retained_payload_bytes(&budget, &cancellation)
                .unwrap()
        );
        assert_eq!(budget.used(), copied.reserved_bytes());
        if let (Value::Decimal(source), Value::Decimal(copied)) = (&value, &*copied) {
            assert_eq!(source.display_scale(), copied.display_scale());
        }
        if let (Value::Array(source), Value::Array(copied)) = (&value, &*copied) {
            assert_eq!(source.dimensions(), copied.dimensions());
            assert_eq!(source.lower_bounds(), copied.lower_bounds());
        }
        drop(copied);
        assert_eq!(budget.used(), 0);
    }
    for bits in [
        (-0.0_f64).to_bits(),
        f64::INFINITY.to_bits(),
        0x7ff8_1234_5678_9abc,
    ] {
        let copied = Value::Float(f64::from_bits(bits))
            .clone_budgeted(&budget, &cancellation)
            .unwrap();
        let Value::Float(value) = *copied else {
            panic!("float copy");
        };
        assert_eq!(value.to_bits(), bits);
    }
}

#[test]
fn copied_payloads_are_independent_and_do_not_adopt_source_spare_capacity() {
    let mut text = String::with_capacity(1 << 18);
    text.push_str("owned");
    let mut source = Value::Str(text);
    let budget = MemoryBudget::new(64);
    let copied = source
        .clone_budgeted(&budget, &CancellationToken::new())
        .unwrap();
    let (Value::Str(original), Value::Str(copy)) = (&mut source, &*copied) else {
        panic!("string values");
    };
    assert_ne!(original.as_ptr(), copy.as_ptr());
    original.replace_range(.., "changed");
    assert_eq!(copy, "owned");
    assert_eq!(budget.used(), copy.capacity());
    drop(source);
    assert_eq!(*copied, Value::Str("owned".into()));
    drop(copied);
    assert_eq!(budget.used(), 0);
}

#[test]
fn empty_value_carriers_and_inline_scalars_need_no_payload_or_traversal_allocation() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    for source in [
        Value::Null,
        Value::Void,
        Value::Bool(false),
        Value::Int(3),
        Value::Float(0.25),
        Value::Str(String::new()),
        Value::Bytes(Vec::new()),
        Value::List(Vec::new()),
        Value::Map(BTreeMap::new()),
    ] {
        assert_eq!(
            *source.clone_budgeted(&budget, &cancellation).unwrap(),
            source
        );
    }
    assert_eq!(budget.peak(), 0);
}

#[test]
fn rejected_partial_copies_release_their_workspace_and_preserve_other_leases() {
    let source = Value::Map(
        [
            ("first".into(), Value::Str("small".repeat(100))),
            ("later".into(), Value::Bytes(vec![7; 1 << 17])),
        ]
        .into(),
    );
    for limit in [64, 512, 2048, 8192, 65536] {
        let budget = MemoryBudget::new(limit);
        let existing = budget.reserve(16).unwrap();
        assert!(matches!(
            source.clone_budgeted(&budget, &CancellationToken::new()),
            Err(ValueRetentionError::Memory(MemoryError::Limit { .. }))
        ));
        assert_eq!(budget.used(), 16);
        drop(existing);
        assert_eq!(budget.used(), 0);
    }
    let Value::Map(fields) = source else {
        panic!("source map");
    };
    assert_eq!(fields["later"], Value::Bytes(vec![7; 1 << 17]));
}

#[test]
fn cancellation_during_chunked_payload_copy_and_after_its_last_step_discards_the_result() {
    for source in [
        Value::Str("한🙂".repeat(10_000)),
        Value::Bytes(vec![8; 100_000]),
    ] {
        let budget = MemoryBudget::new(1 << 20);
        let mut checks = 0;
        let mut at_check = |fail_at| {
            let cancellation = CancellationToken::new();
            source.clone_budgeted_with_check(&budget, || {
                checks += 1;
                if checks == fail_at {
                    cancellation.cancel();
                }
                cancellation.check()
            })
        };
        let copied = at_check(usize::MAX).unwrap();
        drop(copied);
        let last = checks;
        for fail_at in [1, 7, last] {
            let cancellation = CancellationToken::new();
            let mut checks = 0;
            assert!(matches!(
                source.clone_budgeted_with_check(&budget, || {
                    checks += 1;
                    if checks == fail_at {
                        cancellation.cancel();
                    }
                    cancellation.check()
                }),
                Err(ValueRetentionError::Cancelled(_))
            ));
            assert_eq!(checks, fail_at);
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn nested_value_copy_uses_a_charged_traversal_stack_and_preserves_record_order() {
    let budget = MemoryBudget::new(1 << 22);
    let cancellation = CancellationToken::new();
    let mut source =
        Value::Record(vec![("z".into(), Value::Int(1)), ("a".into(), Value::Void)].into());
    for _ in 0..256 {
        source = Value::List(vec![source]);
    }
    let copied = source.clone_budgeted(&budget, &cancellation).unwrap();
    assert_eq!(*copied, source);
    assert!(budget.peak() > copied.reserved_bytes());
    let mut leaf = &*copied;
    for _ in 0..256 {
        let Value::List(values) = leaf else {
            panic!("nested list");
        };
        leaf = &values[0];
    }
    let Value::Record(fields) = leaf else {
        panic!("record leaf");
    };
    assert_eq!(
        fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["z", "a"]
    );
    drop(copied);
    assert_eq!(budget.used(), 0);
}

#[test]
fn transformed_values_share_the_iterative_copy_owner_and_keep_descriptors() {
    use crate::RecordFieldType;
    let source = Value::Row(
        RowValue::typed(
            vec![Value::Array(
                ArrayValue::with_lower_bounds(vec![Value::Int(7), Value::Null], vec![-3])
                    .unwrap()
                    .with_element_type_oid(Some(23)),
            )],
            vec![RecordFieldType {
                oid: 1007,
                type_modifier: -1,
                collation_oid: Some(0),
            }],
        )
        .unwrap(),
    );
    for controlled in [false, true] {
        let budget = MemoryBudget::new(16384);
        let token = CancellationToken::new();
        let control = if controlled {
            ProductionControl::new(&budget, &token, &token)
        } else {
            ProductionControl::uncontrolled()
        };
        let copied = source
            .transform_with_control(&control, |value| -> Result<_, ValueRetentionError> {
                if matches!(value, Value::Int(7)) {
                    return Ok(Some(control.copy_value(&Value::Int(9))?));
                }
                Ok(None)
            })
            .unwrap();
        let Value::Row(row) = &*copied else {
            panic!("row")
        };
        assert_eq!(row.field_types().unwrap()[0].oid, 1007);
        let Value::Array(array) = &row[0] else {
            panic!("array")
        };
        assert_eq!(array.elements(), &[Value::Int(9), Value::Null]);
        assert_eq!(array.element_type_oid(), Some(23));
        assert_eq!(array.lower_bounds(), [-3]);
        drop(copied);
        assert_eq!(budget.used(), 0);
    }
    let budget = MemoryBudget::new(1 << 22);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let mut nested = Value::Int(7);
    for _ in 0..256 {
        nested = Value::List(vec![nested]);
    }
    let copied = nested
        .transform_with_control(&control, |value| -> Result<_, ValueRetentionError> {
            matches!(value, Value::Int(7))
                .then(|| control.copy_value(&Value::Int(9)))
                .transpose()
        })
        .unwrap();
    assert!(budget.peak() > copied.reserved_bytes());
    let mut leaf = &*copied;
    for _ in 0..256 {
        let Value::List(values) = leaf else {
            panic!("list")
        };
        leaf = &values[0];
    }
    assert_eq!(leaf, &Value::Int(9));
    drop(copied);
    assert_eq!(budget.used(), 0);
}

#[test]
fn transformed_subtrees_stop_at_replacements_and_release_all_failed_owners() {
    let source = Value::List(vec![
        Value::Str("first".into()),
        Value::List(vec![Value::Str("unread".into())]),
    ]);
    for limit in [0, 128, 16384] {
        let budget = MemoryBudget::new(limit);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        let result =
            source.transform_with_control(&control, |value| -> Result<_, ValueRetentionError> {
                if matches!(value, Value::List(values) if values.len() == 1) {
                    return Ok(Some(control.copy_value(&Value::Int(9))?));
                }
                assert!(!matches!(value, Value::Str(text) if text == "unread"));
                Ok(None)
            });
        if limit == 16384 {
            assert_eq!(
                *result.unwrap(),
                Value::List(vec![Value::Str("first".into()), Value::Int(9)])
            );
        } else {
            drop(result);
        }
        assert_eq!(budget.used(), 0);
        for token in [&original, &invoking] {
            let result = source.transform_with_control(
                &control,
                |value| -> Result<_, ValueRetentionError> {
                    if matches!(value, Value::Str(_)) {
                        token.cancel();
                    }
                    Ok(None)
                },
            );
            assert!(result.is_err());
            token.reset();
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn caller_cancellation_callback_checks_both_scopes_during_literal_copy() {
    let source = Value::Str("한🙂".repeat(10_000));
    for cancel_original in [true, false] {
        let budget = MemoryBudget::new(1 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let mut checks = 0;
        let result = source.clone_budgeted_with_check(&budget, || {
            checks += 1;
            if checks == 7 {
                if cancel_original {
                    original.cancel();
                } else {
                    invoking.cancel();
                }
            }
            original.check()?;
            invoking.check()
        });
        assert!(matches!(result, Err(ValueRetentionError::Cancelled(_))));
        assert_eq!(checks, 7);
        assert_eq!(budget.used(), 0);
        assert!(budget.peak() > 0);
    }
}

#[test]
fn leaf_production_uses_the_same_admission_without_entering_container_traversal() {
    use crate::{BitStringValue, DatumValue, EnumLabelKey, EnumValue};
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let mut cases = values();
    cases.extend([
        Value::BitString(BitStringValue::try_from_packed(vec![0b1010_0000], 3).unwrap()),
        Value::Datum(DatumValue::new(90005, u32::MAX, vec![1, 2, 3])),
        Value::Enum(
            EnumValue::new(90003, EnumLabelKey::from_bytes(vec![64, 1]).unwrap())
                .with_label_oid(Some(90004)),
        ),
    ]);
    for source in cases {
        let reference_budget = MemoryBudget::new(1 << 22);
        let reference = source.clone_budgeted(&reference_budget, &original).unwrap();
        let expected = reference.reserved_bytes();
        let nested = matches!(
            source,
            Value::List(_)
                | Value::Map(_)
                | Value::Row(_)
                | Value::Array(_)
                | Value::LegacyVector(_)
                | Value::Record(_)
        );
        assert_eq!(source.is_leaf(), !nested);
        let baseline = TRAVERSALS.with(std::cell::Cell::get);
        let ordinary = ProductionControl::uncontrolled()
            .copy_value(&source)
            .unwrap();
        assert!(source.has_same_representation(&ordinary));
        assert!(!ordinary.is_controlled());
        let budget = MemoryBudget::new(reference_budget.peak());
        let control = ProductionControl::new(&budget, &original, &invoking);
        let copied = control.copy_value(&source).unwrap();
        assert!(copied.is_controlled());
        assert!(source.has_same_representation(&copied));
        assert_eq!(copied.reserved_bytes(), expected);
        assert_eq!(budget.used(), expected);
        assert_eq!(
            TRAVERSALS.with(std::cell::Cell::get) - baseline,
            if nested { 2 } else { 0 }
        );
        drop(copied);
        assert_eq!(budget.used(), 0);
        if expected != 0 {
            let short = MemoryBudget::new(expected - 1);
            let control = ProductionControl::new(&short, &original, &invoking);
            assert!(matches!(
                control.copy_value(&source),
                Err(ValueRetentionError::Memory(_))
            ));
            assert_eq!(short.used(), 0);
        }
    }
}
