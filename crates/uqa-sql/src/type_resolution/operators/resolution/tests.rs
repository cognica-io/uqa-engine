//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::catalog::binary_signatures;
use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn json_operator_selection_retains_only_selected_input_types() {
    let path = ColumnType::Array(Box::new(ColumnType::Varchar(None)));
    for limit in [0, 32, 128, 512, 4096, 65536] {
        let budget = MemoryBudget::new(limit);
        let cancellation = CancellationToken::new();
        let control = ProductionControl::new(&budget, &cancellation, &cancellation);
        match named_binary_operator_types_with_control(
            "#>",
            Some(&ColumnType::JsonB),
            Some(&path),
            &control,
        ) {
            Ok(output) => {
                assert_eq!(
                    *output,
                    [
                        ColumnType::JsonB,
                        ColumnType::Array(Box::new(ColumnType::Text)),
                        ColumnType::JsonB
                    ]
                );
                assert_eq!(output.reserved_bytes(), size_of::<ColumnType>());
                assert_eq!(budget.used(), output.reserved_bytes());
                drop(output);
            }
            Err(error) => assert_eq!(error.sqlstate(), Some("53200")),
        }
        assert_eq!(budget.used(), 0);
    }
    for cancel_original in [true, false] {
        let budget = MemoryBudget::new(1 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let error = named_binary_operator_types_with_control(
            "->",
            Some(&ColumnType::JsonB),
            None,
            &ProductionControl::new(&budget, &original, &invoking),
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn controlled_operator_types_preserve_exact_unknown_and_cross_type_selection() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let cases = [
        (
            BinaryOp::Add,
            Some(ColumnType::Integer),
            None,
            [
                ColumnType::Integer,
                ColumnType::Integer,
                ColumnType::Integer,
            ],
        ),
        (
            BinaryOp::Add,
            Some(ColumnType::SmallInteger),
            Some(ColumnType::BigInteger),
            [
                ColumnType::SmallInteger,
                ColumnType::BigInteger,
                ColumnType::BigInteger,
            ],
        ),
        (
            BinaryOp::Subtract,
            Some(ColumnType::Date),
            Some(ColumnType::Date),
            [ColumnType::Date, ColumnType::Date, ColumnType::Integer],
        ),
        (
            BinaryOp::Equal,
            Some(ColumnType::Text),
            Some(ColumnType::Text),
            [ColumnType::Text, ColumnType::Text, ColumnType::Boolean],
        ),
    ];
    for (op, left, right, expected) in cases {
        let output =
            binary_operator_types_with_control(op, left.as_ref(), right.as_ref(), &control)
                .unwrap();
        assert_eq!(*output, expected);
        assert_eq!(
            binary_operator_types(op, left.as_ref(), right.as_ref()).unwrap(),
            expected
        );
        assert_eq!(output.reserved_bytes(), 0);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn polymorphic_operator_outputs_keep_only_their_nested_type_leases() {
    let budget = MemoryBudget::new(1 << 20);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let input = ColumnType::Array(Box::new(ColumnType::Varchar(Some(12))));
    let output =
        binary_operator_types_with_control(BinaryOp::Equal, Some(&input), Some(&input), &control)
            .unwrap();
    assert_eq!(
        *output,
        [
            ColumnType::Array(Box::new(ColumnType::Varchar(None))),
            ColumnType::Array(Box::new(ColumnType::Varchar(None))),
            ColumnType::Boolean
        ]
    );
    assert_eq!(output.reserved_bytes(), 2 * size_of::<ColumnType>());
    assert_eq!(budget.used(), output.reserved_bytes());
    drop(output);
    assert_eq!(budget.used(), 0);
}

#[test]
fn operator_workspace_failure_is_not_rewritten_as_undefined_operator() {
    for limit in [0, 32, 128, 512, 4096, 65536] {
        let budget = MemoryBudget::new(limit);
        let cancellation = CancellationToken::new();
        let control = ProductionControl::new(&budget, &cancellation, &cancellation);
        match binary_operator_types_with_control(
            BinaryOp::Add,
            Some(&ColumnType::Integer),
            Some(&ColumnType::Integer),
            &control,
        ) {
            Ok(output) => {
                assert_eq!(output[2], ColumnType::Integer);
                drop(output);
            }
            Err(error) => assert_eq!(error.sqlstate(), Some("53200")),
        }
        assert_eq!(budget.used(), 0);
    }
    let budget = MemoryBudget::new(1 << 20);
    let cancellation = CancellationToken::new();
    let error = binary_operator_types_with_control(
        BinaryOp::Add,
        Some(&ColumnType::Boolean),
        Some(&ColumnType::Date),
        &ProductionControl::new(&budget, &cancellation, &cancellation),
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42883"));
    assert_eq!(budget.used(), 0);
}

#[test]
fn either_cancellation_stops_operator_type_production_without_retention() {
    for cancel_original in [true, false] {
        let budget = MemoryBudget::new(1 << 20);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let error = binary_operator_types_with_control(
            BinaryOp::Add,
            Some(&ColumnType::Integer),
            Some(&ColumnType::Integer),
            &ProductionControl::new(&budget, &original, &invoking),
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn exact_builtin_operator_selection_needs_no_candidate_workspace() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let mut checked = 0;
    for (name, left, right, result, _, _) in binary_signatures() {
        let scalar = |name| {
            (name != "anyarray")
                .then(|| crate::catalog::type_metadata::builtin_scalar_type_by_name(name))
                .flatten()
        };
        let (Some(left), Some(right), Some(result)) = (scalar(left), scalar(right), scalar(result))
        else {
            continue;
        };
        let selected =
            named_binary_operator_types_with_control(name, Some(left), Some(right), &control)
                .unwrap_or_else(|error| panic!("{left:?} {name} {right:?}: {error}"));
        assert_eq!(&*selected, &[left.clone(), right.clone(), result.clone()]);
        assert_eq!(selected.reserved_bytes(), 0);
        assert_eq!(budget.used(), 0);
        checked += 1;
    }
    assert!(
        checked > 100,
        "the implemented builtin operator catalog must be covered"
    );
}

#[test]
fn containment_operator_identities_and_bounded_types_match_postgresql() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("containment.json")).unwrap();
    let concrete = |name: &str| {
        ColumnType::from_sql_name(match name {
            "anyarray" => "integer[]",
            "anyelement" => "integer",
            "anyrange" => "int4range",
            "anymultirange" => "int4multirange",
            other => other,
        })
        .unwrap()
    };
    for row in reference["operators"].as_array().unwrap() {
        let operator = row[0].as_str().unwrap();
        let left = concrete(row[1].as_str().unwrap());
        let right = concrete(row[2].as_str().unwrap());
        let selected =
            crate::type_resolution::named_binary_operator_catalog_entry(operator, [&left, &right])
                .unwrap();
        assert_eq!(selected.oid, row[3].as_i64().unwrap(), "{row}");
        assert_eq!(selected.function_oid, row[4].as_i64().unwrap(), "{row}");
        let mut succeeded = false;
        for limit in [0, 32, 4096, 65536] {
            let budget = MemoryBudget::new(limit);
            let cancellation = CancellationToken::new();
            let control = ProductionControl::new(&budget, &cancellation, &cancellation);
            match named_binary_operator_types_with_control(
                operator,
                Some(&left),
                Some(&right),
                &control,
            ) {
                Ok(types) => {
                    assert_eq!(
                        *types,
                        [left.clone(), right.clone(), ColumnType::Boolean],
                        "{row}"
                    );
                    assert_eq!(budget.used(), types.reserved_bytes());
                    succeeded = true;
                }
                Err(error) => assert_eq!(error.sqlstate(), Some("53200"), "{row}: {error}"),
            }
            assert_eq!(budget.used(), 0);
        }
        assert!(succeeded, "{row}");
    }
    for (left, right) in [
        ("int4range", "bigint"),
        ("int4range", "int8range"),
        ("int4range", "int8multirange"),
    ] {
        assert!(
            crate::type_resolution::BinaryOperatorInput::from_token("@>")
                .native_types(
                    Some(&concrete(left)),
                    Some(&concrete(right)),
                    None,
                    &ProductionControl::uncontrolled()
                )
                .is_err()
        );
    }
}

#[test]
fn retained_builtin_selections_equal_fresh_selections() {
    let cache = BuiltinSelections::<32>::default();
    let numeric = ColumnType::Numeric {
        precision: Some(15),
        scale: Some(2),
    };
    let cases = [
        ("*", Some(numeric.clone()), Some(ColumnType::Integer)),
        ("-", Some(ColumnType::Integer), Some(numeric.clone())),
        (
            "=",
            Some(ColumnType::Bpchar),
            Some(ColumnType::Character(10)),
        ),
        ("<", Some(ColumnType::Date), None),
        ("+", None, Some(ColumnType::BigInteger)),
        (
            "||",
            Some(ColumnType::Text),
            Some(ColumnType::Varchar(Some(5))),
        ),
    ];
    let control = ProductionControl::uncontrolled();
    for (name, left, right) in &cases {
        let fresh =
            select_binary_operator_types(name, left.as_ref(), right.as_ref(), &control).unwrap();
        for _ in 0..3 {
            let selected =
                select_with_cache(name, left.as_ref(), right.as_ref(), &control, &cache).unwrap();
            assert_eq!(*selected, *fresh, "{left:?} {name} {right:?}");
        }
        let key = selection_key(name, left.as_ref(), right.as_ref()).unwrap();
        assert_eq!(
            cache
                .read()
                .unwrap()
                .get(&key)
                .map(|types| types.map(Clone::clone)),
            Some((*fresh).clone()),
            "{left:?} {name} {right:?}"
        );
    }
    let domain = ColumnType::Domain {
        schema: "public".into(),
        name: "positive".into(),
        oid: 16_384,
        array_oid: None,
        collation_oid: None,
        base: Box::new(ColumnType::Integer),
    };
    assert!(selection_key("+", Some(&domain), Some(&ColumnType::Integer)).is_none());
}

#[test]
fn fresh_builtin_selections_stay_below_the_retained_selection_allowance() {
    let operands = [
        None,
        Some(ColumnType::Boolean),
        Some(ColumnType::SmallInteger),
        Some(ColumnType::Integer),
        Some(ColumnType::BigInteger),
        Some(ColumnType::Real),
        Some(ColumnType::DoublePrecision),
        Some(ColumnType::Numeric {
            precision: Some(15),
            scale: Some(2),
        }),
        Some(ColumnType::Text),
        Some(ColumnType::Varchar(Some(25))),
        Some(ColumnType::Character(10)),
        Some(ColumnType::Date),
        Some(ColumnType::Timestamp),
        Some(ColumnType::TimestampTz),
        Some(ColumnType::Interval),
        Some(ColumnType::Bytea),
        Some(ColumnType::JsonB),
    ];
    let cancellation = CancellationToken::new();
    let mut names: Vec<&str> = binary_signatures().map(|signature| signature.0).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        for left in &operands {
            for right in &operands {
                let budget = MemoryBudget::new(RETAINED_SELECTION_ALLOWANCE);
                let control = ProductionControl::new(&budget, &cancellation, &cancellation);
                let selected =
                    select_binary_operator_types(name, left.as_ref(), right.as_ref(), &control);
                assert_ne!(
                    selected.as_ref().err().and_then(SQLError::sqlstate),
                    Some("53200"),
                    "{left:?} {name} {right:?}"
                );
                assert!(
                    budget.peak() < RETAINED_SELECTION_ALLOWANCE,
                    "{left:?} {name} {right:?}"
                );
            }
        }
    }
}

#[test]
fn modifier_variants_share_one_retained_selection_and_the_retention_stays_bounded() {
    let cache = BuiltinSelections::<32>::default();
    let select = |name: &str, left: Option<&ColumnType>, right: Option<&ColumnType>| {
        select_with_cache(
            name,
            left,
            right,
            &ProductionControl::uncontrolled(),
            &cache,
        )
        .unwrap()
        .into_uncontrolled()
        .unwrap()
    };
    let contains = |name: &str, left: Option<ColumnType>, right: Option<ColumnType>| {
        cache
            .read()
            .unwrap()
            .get(&selection_key(name, left.as_ref(), right.as_ref()).unwrap())
            .is_some()
    };
    let numeric = |precision, scale| ColumnType::Numeric {
        precision: Some(precision),
        scale: Some(scale),
    };
    let first = select("*", Some(&numeric(15, 2)), Some(&ColumnType::Integer));
    let second = select("*", Some(&numeric(7, 3)), Some(&ColumnType::Integer));
    assert_eq!(first, second);
    assert!(contains(
        "*",
        Some(ColumnType::Numeric {
            precision: None,
            scale: None,
        }),
        Some(ColumnType::Integer),
    ));
    assert!(contains(
        "*",
        Some(numeric(15, 2)),
        Some(ColumnType::Integer)
    ));
    assert!(contains(
        "*",
        Some(numeric(7, 3)),
        Some(ColumnType::Integer)
    ));
    let text = select(
        "||",
        Some(&ColumnType::Varchar(Some(12))),
        Some(&ColumnType::Varchar(Some(3))),
    );
    let plain_text = select(
        "||",
        Some(&ColumnType::Varchar(None)),
        Some(&ColumnType::Varchar(None)),
    );
    assert_eq!(text, plain_text);
    assert!(contains(
        "||",
        Some(ColumnType::Varchar(None)),
        Some(ColumnType::Varchar(None)),
    ));
    assert!(contains(
        "||",
        Some(ColumnType::Varchar(Some(12))),
        Some(ColumnType::Varchar(Some(3))),
    ));
}

#[test]
fn jsonb_existence_selects_the_catalog_operator_and_its_procedure() {
    use crate::catalog::operators::{OperandType, OPERATORS};
    let control = ProductionControl::uncontrolled();
    for symbol in ["?", "?|", "?&"] {
        let source = OPERATORS
            .iter()
            .find(|op| op.name == symbol && op.left == OperandType::JsonB)
            .unwrap();
        let left = catalog_type(source.left.catalog_name()).unwrap();
        let right = catalog_type(source.right.catalog_name()).unwrap();
        let selected =
            named_binary_operator_types_with_control(symbol, Some(&left), Some(&right), &control)
                .unwrap();
        assert_eq!(&*selected, &[left, right, ColumnType::Boolean]);
        let identity = crate::type_resolution::named_binary_operator_catalog_entry(
            symbol,
            [&selected[0], &selected[1]],
        )
        .unwrap();
        assert_eq!(identity.oid, i64::from(source.oid));
        assert_eq!(identity.function_oid, i64::from(source.function));
        assert!(crate::type_resolution::unary_operator_by_oid(identity.oid).is_none());
    }
}

#[test]
fn operator_name_index_keeps_catalog_order_and_lookup_visits_only_its_overloads() {
    let allocation = allocation_counter::measure(|| {
        assert_eq!(
            catalog::named("#").len(),
            binary_signatures().filter(|entry| entry.0 == "#").count()
        );
        assert!(catalog::named("unregistered").next().is_none());
        assert!(catalog::by_oid(-1).is_none());
    });
    assert_eq!(allocation.count_total, 0);
    assert!(catalog::named("||")
        .take(3)
        .map(|entry| entry.4)
        .eq([349, 374, 375]));
    for (symbol, operator, function) in [("*", 4394, 4272), ("+", 4392, 4270), ("-", 4393, 4271)] {
        assert!(catalog::named(symbol).any(|entry| {
            entry
                == (
                    symbol,
                    "anymultirange",
                    "anymultirange",
                    "anymultirange",
                    operator,
                    function,
                )
        }));
    }
    let names: std::collections::BTreeSet<_> = binary_signatures().map(|entry| entry.0).collect();
    for name in names {
        assert!(catalog::named(name).eq(binary_signatures().filter(|entry| entry.0 == name)));
    }
    for (name, left, right, result, oid, function) in binary_signatures() {
        let entry = crate::type_resolution::binary_operator_by_oid(oid).unwrap();
        assert_eq!(
            (
                entry.name,
                entry.operand_types,
                entry.result_type,
                entry.function_oid
            ),
            (name, [left, right], result, function)
        );
    }
}
