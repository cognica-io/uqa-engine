//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::DeferredTableFunctionRows;
use std::sync::atomic::{AtomicUsize, Ordering};
use uqa_core::Value;
use uqa_sql::SQLError;

#[test]
fn deferred_rows_start_their_call_at_the_first_row_request() {
    let starts = AtomicUsize::new(0);
    let mut rows = crate::SQLRowStream::from_source(DeferredTableFunctionRows::new(|| {
        starts.fetch_add(1, Ordering::Relaxed);
        Ok(crate::SQLRowStream::new([1, 2].into_iter().map(|value| {
            Ok(crate::PhysicalRow::from_values(vec![Value::Int(value)]))
        })))
    }));
    assert_eq!(starts.load(Ordering::Relaxed), 0);
    let produced = rows.by_ref().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(
        produced,
        [
            crate::PhysicalRow::from_values(vec![Value::Int(1)]),
            crate::PhysicalRow::from_values(vec![Value::Int(2)]),
        ]
    );
    assert!(rows.next().is_none());
    assert_eq!(starts.load(Ordering::Relaxed), 1);

    // A consumer that requests no row never starts the call.
    let unused = AtomicUsize::new(0);
    drop(DeferredTableFunctionRows::new(|| {
        unused.fetch_add(1, Ordering::Relaxed);
        Err(SQLError::Internal("unreachable".into()))
    }));
    assert_eq!(unused.load(Ordering::Relaxed), 0);
}

#[test]
fn deferred_rows_report_a_failed_start_once() {
    let budget = uqa_core::memory::MemoryBudget::new(4096);
    let cancel = uqa_core::CancellationToken::new();
    let control = uqa_core::memory::ProductionControl::new(&budget, &cancel, &cancel);
    let mut rows = DeferredTableFunctionRows::stream_with_control(
        || {
            Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: "step size cannot equal zero".into(),
            })
        },
        &control,
    )
    .unwrap();
    assert!(budget.used() > 0);
    let error = rows.next().unwrap().unwrap_err();
    assert!(error.to_string().contains("step size cannot equal zero"));
    assert_eq!(error.sqlstate(), Some("22023"));
    assert_eq!(budget.used(), 0);
    assert!(rows.next().is_none());
}

#[test]
fn pending_and_started_rows_retain_their_own_allocations() {
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    use uqa_core::CancellationToken;

    let starts = AtomicUsize::new(0);
    let start = || {
        let payload = [1u8; 4096];
        let starts = &starts;
        move || {
            std::hint::black_box(&payload);
            starts.fetch_add(1, Ordering::Relaxed);
            Ok(crate::SQLRowStream::new(std::iter::once(Ok(
                crate::PhysicalRow::default(),
            ))))
        }
    };
    let source_bytes = size_of::<DeferredTableFunctionRows<'_>>();
    let pending_bytes = source_bytes + std::mem::size_of_val(&start());
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let small = MemoryBudget::new(pending_bytes - 1);
    let control = ProductionControl::new(&small, &original, &invoking);
    let denied = allocation_counter::measure(|| {
        let error = DeferredTableFunctionRows::stream_with_control(start(), &control)
            .err()
            .unwrap();
        assert_eq!(error.sqlstate(), Some("53200"));
    });
    assert!(denied.bytes_total < 4096, "{denied:?}");
    assert_eq!(starts.load(Ordering::Relaxed), 0);
    assert_eq!(small.used(), 0);

    let budget = MemoryBudget::new(pending_bytes);
    let control = ProductionControl::new(&budget, &original, &invoking);
    let mut rows = DeferredTableFunctionRows::stream_with_control(start(), &control).unwrap();
    assert_eq!(budget.used(), pending_bytes);
    rows.close().unwrap();
    assert_eq!(budget.used(), 0);
    assert_eq!(starts.load(Ordering::Relaxed), 0);

    let mut rows = DeferredTableFunctionRows::stream_with_control(start(), &control).unwrap();
    assert!(rows.next().unwrap().is_ok());
    assert_eq!(budget.used(), source_bytes);
    assert_eq!(starts.load(Ordering::Relaxed), 1);
    assert!(rows.next().is_none());
    assert_eq!(budget.used(), 0);

    for cancel_original in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        let error = DeferredTableFunctionRows::stream_with_control(start(), &control)
            .err()
            .unwrap();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
        assert_eq!(starts.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn unwinding_a_table_function_start_releases_the_stream_and_callback() {
    let budget = uqa_core::memory::MemoryBudget::new(8192);
    let cancel = uqa_core::CancellationToken::new();
    let control = uqa_core::memory::ProductionControl::new(&budget, &cancel, &cancel);
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let payload = [0u8; 4096];
        let mut rows = DeferredTableFunctionRows::stream_with_control(
            move || {
                std::hint::black_box(&payload);
                panic!("unwind during a pending call")
            },
            &control,
        )
        .unwrap();
        assert!(budget.used() >= 4096);
        let _ = rows.next();
    }));
    assert!(unwind.is_err());
    assert_eq!(budget.used(), 0);
}
