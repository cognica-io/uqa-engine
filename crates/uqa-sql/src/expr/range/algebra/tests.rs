//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ast::BinaryOp, expr::eval_typed_binary_values_with_engine, ColumnType};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken, Value,
};

// Each reference row contains the PostgreSQL 18.4 output of (left + right), (left - right) and (left * right) for the indicated cast type, or its SQLSTATE and primary message. The capture uses UTC.
#[test]
fn operator_results_and_diagnostics_match_postgresql() {
    for row in include_str!("postgresql.tsv").lines() {
        let [ty, left, right, union, difference, intersection]: [&str; 6] =
            row.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let ty = ColumnType::from_sql_name(ty).unwrap();
        let left = Value::Str(left.to_owned());
        let right = Value::Str(right.to_owned());
        for (op, expected) in [
            (BinaryOp::Add, union),
            (BinaryOp::Subtract, difference),
            (BinaryOp::Multiply, intersection),
        ] {
            let budget = MemoryBudget::new(1024 * 1024);
            let cancel = CancellationToken::new();
            let control = ProductionControl::new(&budget, &cancel, &cancel);
            let result = eval_typed_binary_values_with_engine(
                op,
                &left,
                &right,
                None,
                None,
                &control,
                |_| Ok(Some(ty.clone_with_control(&control)?)),
            );
            if let Some(diagnostic) = expected.strip_prefix("ERROR ") {
                let error = result.unwrap_err();
                assert_eq!(
                    format!("{} {error}", error.sqlstate().unwrap()),
                    diagnostic,
                    "{row} {op:?}"
                );
            } else {
                let value = result.unwrap();
                let Value::Datum(datum) = &*value else {
                    panic!("expected a typed arithmetic result for {row} {op:?}");
                };
                assert_eq!(
                    datum.type_oid(),
                    crate::catalog::type_metadata::pg_type_oid(&ty) as u32
                );
                let text = crate::expr::datums::read_with_control(datum, &control).unwrap();
                assert_eq!(*text, Value::Str(expected.to_owned()), "{row} {op:?}");
            }
            assert_eq!(budget.used(), 0, "{row} {op:?}");
        }
    }
}

#[test]
fn multirange_difference_releases_denied_and_cancelled_outputs() {
    let left = Value::Str("{(,)}".into());
    let right = Value::Str("{[1,2),[3,4),[5,6)}".into());
    let ty = ColumnType::Multirange(crate::ast::RangeSubtype::Integer);
    let run = |limit, cancelled| {
        let budget = MemoryBudget::new(limit);
        let cancel = CancellationToken::new();
        let invocation = CancellationToken::new();
        if cancelled {
            invocation.cancel();
        }
        let control = ProductionControl::new(&budget, &cancel, &invocation);
        let result = eval_typed_binary_values_with_engine(
            BinaryOp::Subtract,
            &left,
            &right,
            None,
            None,
            &control,
            |_| Ok(Some(ty.clone_with_control(&control)?)),
        );
        let state = result
            .as_ref()
            .err()
            .map(|error| error.sqlstate().unwrap().to_owned());
        drop(result);
        assert_eq!(budget.used(), 0);
        (state, budget.peak())
    };
    let (state, peak) = run(1024 * 1024, false);
    assert!(state.is_none());
    assert_eq!(run(peak - 1, false).0.as_deref(), Some("53200"));
    assert_eq!(run(peak, true).0.as_deref(), Some("57014"));
}

#[test]
fn integer_datums_skip_range_type_resolution() {
    let memory = MemoryBudget::new(4096);
    let cancel = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancel, &cancel);
    let integer = Value::Datum(uqa_core::DatumValue::new(
        23,
        0,
        7_i32.to_le_bytes().to_vec(),
    ));
    let other = Value::Datum(uqa_core::DatumValue::new(
        23,
        0,
        5_i32.to_le_bytes().to_vec(),
    ));
    let result = eval_typed_binary_values_with_engine(
        BinaryOp::Add,
        &integer,
        &other,
        None,
        None,
        &control,
        |_| panic!("the physical integer type is already known"),
    )
    .unwrap();
    assert_eq!(*result, Value::Int(12));
    drop(result);
    assert_eq!(memory.used(), 0);
}
