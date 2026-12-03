//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::query::set_projection::SetFunctionRuntime;
use crate::{OwnedPhysicalRow, PhysicalRow, RowSchema, ScalarExpr};
use std::sync::{atomic::Ordering, Arc};
use uqa_core::Value;

use super::test_support as runtime;

#[test]
fn deferred_function_calls_share_immutable_inputs_and_read_current_outer_rows() {
    let arguments = vec![ScalarExpr::Literal(Value::Str("x".repeat(64 * 1024)))];
    let call = TableFunctionCall {
        name: "correlated_payload",
        binding: None,
        output_name: "correlated_payload",
        relations: None,
        args: &arguments,
        function_states: None,
        routine_descriptions: None,
        alias: None,
        column_aliases: &[],
        ordinality: false,
        column_types: &[],
    };
    let schema = RowSchema::new(vec!["input".into()]);
    let observer = Arc::new(runtime::Runtime::default());
    let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
    let allocation = allocation_counter::measure(|| {
        let budget = uqa_core::memory::MemoryBudget::new(1024 * 1024);
        let original = uqa_core::CancellationToken::new();
        let invoking = uqa_core::CancellationToken::new();
        let control = uqa_core::memory::ProductionControl::new(&budget, &original, &invoking);
        let call = PreparedFunctionCall::capture(&call, false, &control, |argument| {
            Ok(argument.clone_with_control(&control)?)
        })
        .unwrap();
        let call_bytes = budget.used();
        for expected in 0..512 {
            let outer = OwnedPhysicalRow::new(
                schema.clone(),
                PhysicalRow::from_values(vec![Value::Int(expected)]),
            );
            let mut rows = deferred_function_rows(
                Arc::clone(&call),
                Arc::clone(&runtime),
                &[],
                Some(outer),
                2,
                &control,
            )
            .unwrap();
            assert!(
                budget.used() > call_bytes,
                "the pending function stream must own its allocations"
            );
            assert_eq!(observer.calls.load(Ordering::Relaxed), expected as usize);
            let row = rows.next().unwrap().unwrap();
            assert_eq!(row.value(0), Some(&Value::Int(expected)));
            assert_eq!(row.value(1), Some(&Value::Int(64 * 1024)));
            assert!(rows.next().is_none());
            assert_eq!(budget.used(), call_bytes);
            assert_eq!(
                observer.calls.load(Ordering::Relaxed),
                expected as usize + 1
            );
        }
        for token in [&original, &invoking] {
            let outer = OwnedPhysicalRow::new(
                schema.clone(),
                PhysicalRow::from_values(vec![Value::Int(512)]),
            );
            let mut rows = deferred_function_rows(
                Arc::clone(&call),
                Arc::clone(&runtime),
                &[],
                Some(outer),
                2,
                &control,
            )
            .unwrap();
            token.cancel();
            assert_eq!(rows.next().unwrap().unwrap_err().sqlstate(), Some("57014"));
            assert_eq!(observer.calls.load(Ordering::Relaxed), 512);
            rows.close().unwrap();
            token.reset();
            assert_eq!(budget.used(), call_bytes);
        }
        drop(deferred_function_rows(Arc::clone(&call), runtime, &[], None, 2, &control).unwrap());
        assert_eq!(observer.calls.load(Ordering::Relaxed), 512);
    });
    // Preparing one immutable 64 KiB argument must not copy it for each of 512 outer rows.
    assert!(allocation.bytes_total <= 1024 * 1024, "{allocation:?}");
    eprintln!("shared function inputs: {allocation:?}");
}

#[test]
fn unbound_calls_admit_captured_arguments_without_a_bound_column_index() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    let arguments: Vec<_> = (0..64)
        .map(|n| ScalarExpr::Column(format!("input_{n}").into()))
        .collect();
    let call = TableFunctionCall {
        name: "payload",
        binding: None,
        output_name: "payload",
        relations: None,
        args: &arguments,
        function_states: None,
        routine_descriptions: None,
        alias: None,
        column_aliases: &[],
        ordinality: false,
        column_types: &[],
    };
    let cancel = CancellationToken::new();
    let capture = |budget: &MemoryBudget, bound| {
        let control = ProductionControl::new(budget, &cancel, &cancel);
        PreparedFunctionCall::capture(&call, bound, &control, |argument| {
            Ok(argument.clone_with_control(&control)?)
        })
    };
    let reference = MemoryBudget::new(1 << 20);
    drop(capture(&reference, false).unwrap());
    assert_eq!(reference.used(), 0);
    let limit = MemoryBudget::new(reference.peak());
    let call = capture(&limit, false).unwrap();
    assert!(limit.used() > 0);
    drop(call);
    assert_eq!(
        capture(&limit, true).err().unwrap().sqlstate(),
        Some("53200")
    );
    assert_eq!(limit.used(), 0);
    drop(capture(&reference, true).unwrap());
    assert!(reference.peak() > limit.limit());
    cancel.cancel();
    assert_eq!(
        capture(&limit, false).err().unwrap().sqlstate(),
        Some("57014")
    );
    assert_eq!(limit.used(), 0);
}
