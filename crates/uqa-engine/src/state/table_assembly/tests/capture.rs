//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{check_header_admission, contents, StorageReadControl};
use crate::state::StorageContext;

#[test]
fn native_table_capture_registration_retains_headers_and_original_generations() {
    let state = StorageContext::memory();
    let control = StorageReadControl::with_limit(8 << 20);
    let table = contents(&control, 1 << 20)
        .into_state(Some(&control))
        .unwrap();
    let before = control.memory().used();
    let columns = table.columns.generation();
    let table = state.table_state(table, Some(&control)).unwrap();
    assert_eq!(
        control.memory().used(),
        before + table.captured_source_header_bytes()
    );
    let occupied = control
        .memory()
        .reserve(control.memory().available())
        .unwrap();
    control.cancellation().cancel();
    let output = StorageReadControl::with_limit(8 << 20);
    let cut = state
        .memory_capture
        .as_ref()
        .unwrap()
        .capture(&output)
        .unwrap();
    let key = table.columns.key().unwrap();
    table.columns.write().publish(Vec::new()).unwrap();
    let saved = key.captured(&cut).unwrap();
    assert!(saved.get().unwrap().shares_definition(&columns));
    drop((columns, table, state, occupied));
    assert!(control.memory().used() > 1 << 20);
    assert_eq!(saved.get().unwrap().len(), 1);
    drop((saved, cut));
    assert_eq!(control.memory().used(), 0);
    assert_eq!(output.memory().used(), 0);
}

#[test]
fn native_table_capture_registration_retires_every_rejected_source_prefix() {
    let state = StorageContext::memory();
    let probe = StorageReadControl::with_limit(1 << 20);
    let prepare =
        |control: &StorageReadControl| contents(control, 1024).into_state(Some(control)).unwrap();
    let table = prepare(&probe);
    let table = state.table_state(table, Some(&probe)).unwrap();
    let total = table.captured_source_header_bytes();
    drop(table);
    assert_eq!(probe.memory().used(), 0);
    check_header_admission(total, prepare, |table, control| {
        state.table_state(table, Some(control))
    });
}
