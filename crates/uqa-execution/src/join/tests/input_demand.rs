//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Empty probes preserve `PostgreSQL`'s demand for independent function inputs.

use super::*;

#[test]
fn strict_hash_join_keys_report_the_first_observable_operand() {
    use uqa_sql::{ast::BinaryOp, ColumnType};

    for bytes in [1, 64 * 1024] {
        for (text, integer, divide, text_first, expected) in [
            (Some("s"), None, false, true, Some("42P22")),
            (Some("s"), None, false, false, None),
            (Some("s"), Some(0), true, true, Some("42P22")),
            (Some("s"), Some(0), true, false, Some("22012")),
            (None, Some(0), true, true, None),
            (None, Some(0), true, false, Some("22012")),
        ] {
            let input = |name: &str| {
                let schema = RowSchema::with_qualified_types(
                    name,
                    vec!["k".into(), "p".into()],
                    vec![Some(ColumnType::Text), Some(ColumnType::Integer)],
                );
                let row = PhysicalRow::from_values(vec![
                    text.map_or(Value::Null, |s| Value::Str(s.into())),
                    integer.map_or(Value::Null, Value::Int),
                ]);
                Box::new(TableScan::from_physical_rows(schema, vec![row]))
            };
            let keys = |name: &str| {
                let column = |key: &str| ScalarExpr::QualifiedColumn {
                    qualifier: name.into(),
                    column: key.into(),
                };
                let text = column("k");
                let integer = column("p");
                let number = if divide {
                    ScalarExpr::Binary {
                        op: BinaryOp::Divide,
                        lhs: Box::new(ScalarExpr::Literal(Value::Int(1))),
                        rhs: Box::new(integer),
                    }
                } else {
                    integer
                };
                if text_first {
                    vec![text, number]
                } else {
                    vec![number, text]
                }
            };
            let mut join = HashJoin::new_with_work_mem(
                input("l"),
                input("r"),
                JoinKind::Inner,
                keys("l"),
                keys("r"),
                evaluator(),
                ResultRow::new(),
                ResultRow::new(),
                bytes,
            )
            .with_hash_collations(
                ProductionControl::uncontrolled()
                    .finish(
                        if text_first {
                            vec![Some(0)]
                        } else {
                            vec![None, Some(0)]
                        },
                        None,
                    )
                    .unwrap(),
            );
            assert_eq!(join.left_key_positions.is_some(), !divide);
            match run_to_rows(&mut join) {
                Ok((_, rows)) => {
                    assert!(rows.is_empty());
                    assert_eq!(
                        expected, None,
                        "text first={text_first}, divide={divide}, work_mem={bytes}"
                    );
                }
                Err(ExecError::SQL(error)) => {
                    assert_eq!(
                        error.sqlstate(),
                        expected,
                        "{error}, text first={text_first}, divide={divide}, work_mem={bytes}"
                    );
                }
                Err(error) => panic!("{error}"),
            }
        }
    }
}

#[test]
fn hash_join_resumes_duplicate_candidates_before_later_residual_errors() {
    for bytes in [1, 64 * 1024] {
        for kind in [
            JoinKind::Inner,
            JoinKind::Left,
            JoinKind::Right,
            JoinKind::Full,
        ] {
            for build_left in [false, true] {
                if build_left && kind != JoinKind::Inner {
                    continue;
                }
                let key = if build_left { "l.k" } else { "r.k" };
                let value = if build_left { "l.x" } else { "r.x" };
                let probe_key = if build_left { "r.k" } else { "l.k" };
                let build = TableScan::from_rows(
                    vec![key.into(), value.into()],
                    [1, 2]
                        .map(|n| row(&[(key, Value::Int(1)), (value, Value::Int(n))]))
                        .into(),
                );
                let calls = Arc::new(AtomicUsize::new(0));
                let observed = Arc::clone(&calls);
                let probe = crate::PhysicalRowIteratorScan::new(
                    RowSchema::new(vec![probe_key.into()]),
                    Box::new((0..2).map(move |_| {
                        observed.fetch_add(1, Ordering::Relaxed);
                        Ok(PhysicalRow::from_values(vec![Value::Int(1)]))
                    })),
                );
                let (left, right): (Box<dyn PhysicalOperator>, Box<dyn PhysicalOperator>) =
                    if build_left {
                        (Box::new(build), Box::new(probe))
                    } else {
                        (Box::new(probe), Box::new(build))
                    };
                let predicate = ScalarExpr::Binary {
                    op: uqa_sql::ast::BinaryOp::Greater,
                    lhs: Box::new(ScalarExpr::Binary {
                        op: uqa_sql::ast::BinaryOp::Divide,
                        lhs: Box::new(ScalarExpr::Literal(Value::Int(10))),
                        rhs: Box::new(ScalarExpr::Binary {
                            op: uqa_sql::ast::BinaryOp::Subtract,
                            lhs: Box::new(ScalarExpr::Literal(Value::Int(2))),
                            rhs: Box::new(ScalarExpr::Column(value.into())),
                        }),
                    }),
                    rhs: Box::new(ScalarExpr::Literal(Value::Int(0))),
                };
                let mut join = HashJoin::new_with_work_mem_and_predicate(
                    left,
                    right,
                    kind,
                    vec![ScalarExpr::Column("l.k".into())],
                    vec![ScalarExpr::Column("r.k".into())],
                    Some(predicate),
                    evaluator(),
                    ResultRow::new(),
                    ResultRow::new(),
                    bytes,
                );
                join.build_left = build_left;
                join.open().unwrap();
                assert_eq!(calls.load(Ordering::Relaxed), 0);
                assert_eq!(
                    join.next_with_demand(crate::physical::demand::ONE)
                        .unwrap()
                        .unwrap()
                        .len(),
                    1
                );
                assert_eq!(calls.load(Ordering::Relaxed), 1);
                assert!(join
                    .next_with_demand(crate::physical::demand::ONE)
                    .unwrap_err()
                    .to_string()
                    .contains("division by zero"));
                assert_eq!(calls.load(Ordering::Relaxed), 1);
                join.close().unwrap();
            }
        }
    }
}

#[test]
fn nested_loop_consumes_only_the_requested_prefix_even_when_it_spills() {
    for kind in [
        JoinKind::Cross,
        JoinKind::Inner,
        JoinKind::Left,
        JoinKind::Right,
        JoinKind::Full,
    ] {
        for bytes in [1, 64 * 1024] {
            for fail_right in [false, true] {
                let left_calls = Arc::new(AtomicUsize::new(0));
                let right_calls = Arc::new(AtomicUsize::new(0));
                let scan = |name: &str, calls: Arc<AtomicUsize>, fails: bool| {
                    crate::PhysicalRowIteratorScan::new(
                        RowSchema::new(vec![name.into()]),
                        Box::new((0..2).filter_map(move |index| {
                            if index == 1 && !fails {
                                return None;
                            }
                            calls.fetch_add(1, Ordering::Relaxed);
                            Some(if index == 0 {
                                Ok(PhysicalRow::from_values(vec![Value::Int(1)]))
                            } else {
                                Err(ExecError::Other("unrequested input row".into()))
                            })
                        })),
                    )
                };
                let mut join = NestedLoopJoin::new_with_work_mem(
                    Box::new(scan("l.k", Arc::clone(&left_calls), !fail_right)),
                    Box::new(scan("r.k", Arc::clone(&right_calls), fail_right)),
                    kind,
                    None,
                    evaluator(),
                    ResultRow::new(),
                    ResultRow::new(),
                    bytes,
                );
                join.open().unwrap();
                assert_eq!(left_calls.load(Ordering::Relaxed), 0);
                assert_eq!(right_calls.load(Ordering::Relaxed), 0);
                let batch = join
                    .next_with_demand(crate::physical::demand::ONE)
                    .unwrap()
                    .unwrap();
                assert_eq!(batch.len(), 1, "{kind:?}, {bytes}, {fail_right}");
                assert_eq!(left_calls.load(Ordering::Relaxed), 1);
                assert_eq!(right_calls.load(Ordering::Relaxed), 1);
                assert_eq!(join.right_input_has_spilled(), bytes == 1);
                assert!(join
                    .next_with_demand(crate::physical::demand::ONE)
                    .unwrap_err()
                    .to_string()
                    .contains("unrequested input row"));
                join.close().unwrap();
                assert_eq!(
                    left_calls.load(Ordering::Relaxed),
                    if fail_right { 1 } else { 2 }
                );
                assert_eq!(
                    right_calls.load(Ordering::Relaxed),
                    if fail_right { 2 } else { 1 }
                );
            }
        }
    }
}

#[test]
fn a_unique_nested_loop_reuses_the_prefix_and_stops_after_the_first_match() {
    for bytes in [1, 64 * 1024] {
        for (outer, reads) in [([2, 1, 2], 2), ([1, 4, 2], 3)] {
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            let right = crate::PhysicalRowIteratorScan::new(
                RowSchema::new(vec!["r.k".into()]),
                Box::new((1..=3).map(move |value| {
                    observed.fetch_add(1, Ordering::Relaxed);
                    Ok(PhysicalRow::from_values(vec![Value::Int(value)]))
                })),
            );
            let left = TableScan::from_rows(
                vec!["l.k".into()],
                outer.map(|k| row(&[("l.k", Value::Int(k))])).into(),
            );
            let mut join = NestedLoopJoin::new_with_work_mem(
                Box::new(left),
                Box::new(right),
                JoinKind::Left,
                Some(ScalarExpr::Binary {
                    op: uqa_sql::ast::BinaryOp::Equal,
                    lhs: Box::new(ScalarExpr::Column("l.k".into())),
                    rhs: Box::new(ScalarExpr::Column("r.k".into())),
                }),
                evaluator(),
                ResultRow::new(),
                ResultRow::new(),
                bytes,
            )
            .with_single_match(true);
            let (_, result) = run_to_rows(&mut join).unwrap();
            assert_eq!(calls.load(Ordering::Relaxed), reads);
            assert_eq!(
                result,
                outer.map(|k| row(&[
                    ("l.k", Value::Int(k)),
                    ("r.k", if k > 3 { Value::Null } else { Value::Int(k) }),
                ]))
            );
        }
    }
}

#[test]
fn nested_loop_replays_each_consumed_right_prefix_without_repeating_its_effects() {
    for bytes in [1, 64 * 1024] {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let right = crate::PhysicalRowIteratorScan::new(
            RowSchema::new(vec!["r.k".into()]),
            Box::new((1..=3).map(move |value| {
                observed.fetch_add(1, Ordering::Relaxed);
                Ok(PhysicalRow::from_values(vec![Value::Int(value)]))
            })),
        );
        let left = TableScan::from_rows(
            vec!["l.k".into()],
            vec![
                row(&[("l.k", Value::Int(1))]),
                row(&[("l.k", Value::Int(2))]),
            ],
        );
        let mut join = NestedLoopJoin::new_with_work_mem(
            Box::new(left),
            Box::new(right),
            JoinKind::Cross,
            None,
            evaluator(),
            ResultRow::new(),
            ResultRow::new(),
            bytes,
        );
        join.open().unwrap();
        let mut actual = Vec::new();
        while let Some(batch) = join.next_with_demand(crate::physical::demand::ONE).unwrap() {
            assert_eq!(batch.len(), 1);
            actual.push(
                batch
                    .schema
                    .view(&batch.rows[0])
                    .get("r.k")
                    .cloned()
                    .unwrap(),
            );
        }
        join.close().unwrap();
        assert_eq!(actual, [1, 2, 3, 1, 2, 3].map(Value::Int));
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }
}

#[test]
fn empty_left_inputs_request_right_rows_only_when_the_join_preserves_them() {
    let oracle: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tests/parity/pg18/lateral_functions_oracle.expected.json"
    ))
    .unwrap();
    for (kind, name) in [
        (JoinKind::Cross, "cross"),
        (JoinKind::Inner, "inner"),
        (JoinKind::Left, "left"),
        (JoinKind::Right, "right"),
        (JoinKind::Full, "full"),
    ] {
        let id = format!("empty_volatile_{name}");
        let reference = oracle["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["id"] == id)
            .unwrap();
        let expected_rows = reference["results"][0]["rows"].as_array().unwrap().len();
        for hash in [false, true] {
            if hash && kind == JoinKind::Cross {
                continue;
            }
            for bytes in [1, 64 * 1024] {
                let requested = Arc::new(AtomicUsize::new(0));
                let calls = Arc::clone(&requested);
                let right = crate::PhysicalRowIteratorScan::new(
                    RowSchema::with_types(
                        vec!["r.k".into()],
                        vec![Some(uqa_sql::ColumnType::Integer)],
                    ),
                    Box::new((1..=2).map(move |value| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Ok(PhysicalRow::from_values(vec![Value::Int(value)]))
                    })),
                );
                let left = TableScan::from_rows(vec!["l.k".into()], vec![]);
                let mut join: Box<dyn PhysicalOperator> = if hash {
                    let mut join = HashJoin::new_with_work_mem(
                        Box::new(left),
                        Box::new(right),
                        kind,
                        vec![ScalarExpr::Column("l.k".into())],
                        vec![ScalarExpr::Column("r.k".into())],
                        evaluator(),
                        ResultRow::new(),
                        ResultRow::new(),
                        bytes,
                    );
                    // Exercise an empty probe even when a different cardinality estimate could choose it as the build input.
                    join.build_left = false;
                    Box::new(join)
                } else {
                    Box::new(NestedLoopJoin::new_with_work_mem(
                        Box::new(left),
                        Box::new(right),
                        kind,
                        None,
                        evaluator(),
                        ResultRow::new(),
                        ResultRow::new(),
                        bytes,
                    ))
                };
                let (_, rows) = run_to_rows(join.as_mut()).unwrap();
                assert_eq!(
                    rows.len(),
                    expected_rows,
                    "{id}, hash={hash}, bytes={bytes}"
                );
                assert_eq!(
                    requested.load(Ordering::Relaxed),
                    expected_rows,
                    "{id}, hash={hash}, bytes={bytes}"
                );
            }
        }
    }
}

#[test]
fn duplicate_inner_joins_keep_the_positional_index_in_both_build_directions() {
    for build_left in [false, true] {
        let input = |name: &str, id: &str, count: i64| {
            TableScan::from_rows(
                vec![name.into(), id.into()],
                (0..count)
                    .map(|i| row(&[(name, Value::Int(7)), (id, Value::Int(i))]))
                    .collect(),
            )
        };
        let left_rows = if build_left { 3 } else { 9 };
        let right_rows = if build_left { 9 } else { 3 };
        let mut join = HashJoin::new_with_work_mem(
            Box::new(input("lk", "li", left_rows)),
            Box::new(input("rk", "ri", right_rows)),
            JoinKind::Inner,
            vec![ScalarExpr::Column("lk".into())],
            vec![ScalarExpr::Column("rk".into())],
            evaluator(),
            ResultRow::new(),
            ResultRow::new(),
            64 * 1024,
        );
        join.open().unwrap();
        assert_eq!(join.builds_left_input(), build_left);
        for probe in 0..9 {
            for build in 0..3 {
                let batch = join
                    .next_with_demand(crate::physical::demand::ONE)
                    .unwrap()
                    .unwrap();
                assert_eq!(batch.rows.len(), 1);
                assert!(join.streaming.as_ref().unwrap().uses_direct_index());
                let (left, right) = if build_left {
                    (build, probe)
                } else {
                    (probe, build)
                };
                assert_eq!(batch.rows[0].value(1), Some(&Value::Int(left)));
                assert_eq!(batch.rows[0].value(3), Some(&Value::Int(right)));
            }
        }
        assert!(join.next().unwrap().is_none());
        join.close().unwrap();
    }
}
