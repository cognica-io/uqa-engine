//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{document_store::Document, MemoryDocumentStore};
use uqa_core::Value;

fn page_lengths(store: &dyn DocumentStore, control: &StorageReadControl) -> Vec<(u32, usize)> {
    let mut rows = Vec::new();
    visit_pages(store, 0..=i32::MAX as u32, control, |number, bytes| {
        rows.push((number, bytes.len()));
        Ok(())
    })
    .unwrap();
    rows
}

#[test]
fn memory_large_object_edits_admit_all_changed_pages_before_publication() {
    let denied = |error| {
        matches!(
            error,
            LargeObjectError::Storage(StorageBackendError::Memory(
                uqa_core::memory::MemoryError::Limit { .. }
            ))
        )
    };
    let owner = uqa_core::memory::MemoryBudget::new(48 << 10);
    let mut pages = MemoryLargeObjectPages::new(&owner);
    let working = StorageReadControl::with_limit(512 << 10);
    pages
        .edit(41, PageChange::Write(0, &[0x61]), &working)
        .unwrap();
    let original = pages.get(41).unwrap().clone();
    let owner_used = owner.used();
    let input = vec![0x62; 128 << 10];
    let result = pages.edit(41, PageChange::Write(0, &input), &working);
    assert!(
        result.is_err_and(denied),
        "a 128 KiB edit exceeded the 48 KiB storage allowance"
    );
    assert!(std::sync::Arc::ptr_eq(&original, pages.get(41).unwrap()));
    assert_eq!(owner.used(), owner_used);
    assert_eq!(working.memory().used(), 0);
    let small_request = StorageReadControl::with_limit(8 << 10);
    assert!(pages
        .edit(41, PageChange::Write(0, &input[..16 << 10]), &small_request)
        .is_err_and(denied));
    assert!(std::sync::Arc::ptr_eq(&original, pages.get(41).unwrap()));
    assert_eq!(small_request.memory().used(), 0);
    assert!(small_request.memory().peak() > PAGE_BYTES);
    pages
        .edit(41, PageChange::Write(4 << 10, &input[..6 << 10]), &working)
        .unwrap();
    assert!(owner.used() >= 6 << 10);
    assert_eq!(working.memory().used(), 0);
    pages.edit(41, PageChange::Clear, &small_request).unwrap();
    drop(original);
    assert_eq!(owner.used(), 0);
}

#[test]
fn memory_directory_keeps_page_generations_independent_across_edits_and_unlink() {
    let control = StorageReadControl::with_limit(2 << 20);
    let mut directory = MemoryLargeObjectPages::default();
    for oid in [1, 2] {
        directory
            .edit(oid, PageChange::Write(2048, &[0xff]), &control)
            .unwrap();
    }
    let original = directory.clone();
    let snapshot = directory.capture(&control).unwrap();
    let too_small = StorageReadControl::with_limit(1);
    assert!(directory.capture(&too_small).is_err());
    assert_eq!(too_small.memory().used(), 0);
    let failure = directory.edit(1, PageChange::Truncate(-1), &control);
    assert!(matches!(failure, Err(LargeObjectError::Truncate(-1))));
    assert!(std::sync::Arc::ptr_eq(
        original.get(1).unwrap(),
        directory.get(1).unwrap()
    ));
    directory
        .edit(1, PageChange::Truncate(0), &control)
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(
        original.get(2).unwrap(),
        directory.get(2).unwrap()
    ));
    directory.remove(2).unwrap();
    assert!(directory.get(2).is_none());
    assert_eq!(
        page_lengths(directory.get(1).unwrap().as_ref(), &control),
        [(0, 0)]
    );
    for oid in [1, 2] {
        assert_eq!(
            page_lengths(snapshot.get(&oid).unwrap().as_ref(), &control),
            [(1, 1)]
        );
    }
    drop(snapshot);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn sparse_writes_and_boundary_truncation_preserve_postgresql_page_rows() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    assert_eq!(size(&store, &control).unwrap(), 0);
    write(&mut store, 4098, &[0xe2, 0xa9], &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(2, 4)]);
    let mut bytes = [0xff; 12];
    assert_eq!(read(&store, 4093, &mut bytes, &control).unwrap(), 7);
    assert_eq!(
        bytes,
        [0, 0, 0, 0, 0, 0xe2, 0xa9, 0xff, 0xff, 0xff, 0xff, 0xff]
    );
    let snapshot = store.snapshot_with_control(&control).unwrap();
    truncate(&mut store, 2048, &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(1, 0)]);
    truncate(&mut store, 6147, &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(1, 0), (3, 3)]);
    write(&mut store, 2046, &[0, 0x80, 0xfe, 0xff], &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(0, 2048), (1, 2), (3, 3)]);
    assert_eq!(size(&store, &control).unwrap(), 6147);
    assert_eq!(read(&store, 2044, &mut bytes, &control).unwrap(), 12);
    assert_eq!(bytes, [0, 0, 0, 0x80, 0xfe, 0xff, 0, 0, 0, 0, 0, 0]);
    assert_eq!(size(snapshot.as_ref(), &control).unwrap(), 4100);
    assert_eq!(page_lengths(snapshot.as_ref(), &control), [(2, 4)]);
}

#[test]
fn overwrite_and_truncate_retain_only_the_selected_bytes() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    write(&mut store, 0, &[36; PAGE_BYTES], &control).unwrap();
    write(&mut store, 2, &[1, 2], &control).unwrap();
    truncate(&mut store, 6, &control).unwrap();
    truncate(&mut store, 8, &control).unwrap();
    let mut result = [0; 8];
    assert_eq!(read(&store, 0, &mut result, &control).unwrap(), 8);
    assert_eq!(result, [36, 36, 1, 2, 36, 36, 0, 0]);
    truncate(&mut store, 0, &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(0, 0)]);
}

#[test]
fn highest_sparse_offset_needs_only_one_data_page_and_rejects_overflow() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    write(&mut store, MAX_BYTES, &[], &control).unwrap();
    assert!(store.is_empty().unwrap());
    write(&mut store, MAX_BYTES - 1, &[0x77], &control).unwrap();
    assert_eq!(store.len().unwrap(), 1);
    assert!(matches!(
        write(&mut store, MAX_BYTES, &[1], &control),
        Err(LargeObjectError::Write(1))
    ));
    assert!(matches!(
        truncate(&mut store, -1, &control),
        Err(LargeObjectError::Truncate(-1))
    ));
    assert!(matches!(
        read(&store, -1, &mut [], &control),
        Err(LargeObjectError::Seek(-1))
    ));
    let mut bytes = [0x55; 3];
    assert_eq!(
        read(&store, MAX_BYTES - 1, &mut bytes, &control).unwrap(),
        1
    );
    assert_eq!(bytes, [0x77, 0x55, 0x55]);
    truncate(&mut store, MAX_BYTES, &control).unwrap();
    assert_eq!(
        page_lengths(&store, &control).last(),
        Some(&(i32::MAX as u32, 0))
    );
    assert_eq!(size(&store, &control).unwrap(), MAX_BYTES);
}

#[test]
fn malformed_page_identities_and_binary_payloads_are_rejected() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    for (id, invalid) in [
        (1, Value::Bytes(vec![0; PAGE_BYTES + 1])),
        (1, Value::Str("bad".into())),
        (1 + i32::MAX as u64, Value::Bytes(vec![1])),
        (2 + i32::MAX as u64, Value::Bytes(vec![])),
    ] {
        store
            .put(id, Document::from([("data".into(), invalid)]))
            .unwrap();
        assert!(size(&store, &control).is_err());
        store.clear().unwrap();
    }
}

#[test]
fn failed_read_admission_leaves_the_snapshot_usable() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    write(&mut store, 0, &[7, 8], &control).unwrap();
    let snapshot = store.snapshot_with_control(&control).unwrap();
    let tiny = StorageReadControl::with_limit(1);
    assert!(read(snapshot.as_ref(), 0, &mut [0; 2], &tiny).is_err());
    assert_eq!(tiny.memory().used(), 0);
    let mut data = [0; 2];
    assert_eq!(read(snapshot.as_ref(), 0, &mut data, &control).unwrap(), 2);
    assert_eq!(data, [7, 8]);
}

#[test]
fn sparse_catalog_scans_and_truncation_cross_multiple_identity_batches() {
    let mut store = MemoryDocumentStore::default();
    let control = StorageReadControl::with_limit(2 << 20);
    for number in 0_u32..70 {
        let offset = i64::from(2 * number) * PAGE_BYTES as i64;
        write(&mut store, offset, &[number as u8], &control).unwrap();
    }
    let mut rows = Vec::new();
    visit_pages(&store, 3..=135, &control, |number, bytes| {
        assert_eq!(bytes, [number as u8 / 2]);
        rows.push(number);
        Ok(())
    })
    .unwrap();
    assert_eq!(rows, (4..=134).step_by(2).collect::<Vec<_>>());
    truncate(&mut store, PAGE_BYTES as i64, &control).unwrap();
    assert_eq!(page_lengths(&store, &control), [(0, 1), (1, 0)]);
}
