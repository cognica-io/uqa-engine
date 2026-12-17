//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session-level model record conformance shared by native and Key/Value providers.

use super::{expect, expect_eq};
use crate::{
    model_records::{
        ModelChange, ModelEdit, ModelNamespace, ModelRead, ModelRecordKind, ModelSection,
        ModelStore, ModelWrite,
    },
    read_control::StorageReadControl,
    PersistentStorageBackend, StorageBackendError, StorageBackendResult, StorageSavepointId,
};
use std::{
    num::NonZeroU32,
    ops::Bound::{self, Excluded, Included, Unbounded},
};

fn namespace() -> ModelNamespace {
    ModelNamespace::new([25; 16], [52; 16]).expect("nonzero identity")
}
fn data() -> ModelSection {
    ModelSection {
        namespace: namespace(),
        section: NonZeroU32::MIN,
        kind: ModelRecordKind::Data,
    }
}
fn counter() -> ModelSection {
    ModelSection {
        section: NonZeroU32::MAX,
        kind: ModelRecordKind::Counter,
        ..data()
    }
}
fn edit<'a>(
    key: &'a [u8],
    expected: Option<&'a [u8]>,
    replacement: Option<&'a [u8]>,
) -> ModelChange<'a> {
    ModelChange {
        section: data().section,
        key,
        edit: ModelEdit::Replace {
            expected,
            replacement,
        },
    }
}
fn add(delta: i64) -> ModelChange<'static> {
    ModelChange {
        section: counter().section,
        key: b"count",
        edit: ModelEdit::Add(delta),
    }
}
fn model(backend: &dyn PersistentStorageBackend) -> StorageBackendResult<&dyn ModelStore> {
    backend
        .model_store()
        .ok_or_else(|| StorageBackendError::Other("model record capability missing".into()))
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn read(
    store: &dyn ModelStore,
    section: ModelSection,
    start: Bound<&[u8]>,
    end: Bound<&[u8]>,
    limit: NonZeroU32,
) -> StorageBackendResult<Rows> {
    let mut rows = Vec::new();
    store.visit(
        ModelRead {
            section,
            start,
            end,
            limit,
        },
        &StorageReadControl::with_limit(1 << 20),
        &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()));
            Ok(true)
        },
    )?;
    Ok(rows)
}

fn count(store: &dyn ModelStore, n: i64) -> StorageBackendResult<()> {
    expect_eq(
        &read(store, counter(), Unbounded, Unbounded, NonZeroU32::MAX)?,
        &vec![(b"count".to_vec(), n.to_be_bytes().to_vec())],
        "model counter",
    )
}

/// Use two independent logical sessions on a fresh database. Hold the
/// snapshot while a peer publishes a disjoint key and an overlapping count.
pub fn verify_model_records(
    first: &dyn PersistentStorageBackend,
    second: &dyn PersistentStorageBackend,
) -> StorageBackendResult<()> {
    let a = model(first)?;
    let b = model(second)?;
    let control = StorageReadControl::with_limit(1 << 20);
    let put = |target: &dyn ModelStore, edits: &[ModelChange<'_>]| {
        target.apply(namespace(), ModelWrite::Stage(edits), &control)
    };
    expect(
        put(a, &[add(1)]).is_err(),
        "model write outside a transaction",
    )?;
    first.begin_transaction()?;
    put(
        a,
        &[
            edit(b"", None, Some(b"")),
            edit(b"a", None, Some(b"1")),
            edit(b"a", Some(b"1"), Some(b"2")),
            add(1),
            add(2),
        ],
    )?;
    let mark = StorageSavepointId::allocate();
    first.savepoint(mark)?;
    put(a, &[edit(b"a", Some(b"2"), None), add(-1)])?;
    count(a, 2)?;
    first.rollback_to_savepoint(mark)?;
    first.release_savepoint(mark)?;
    count(a, 3)?;
    expect(
        put(
            a,
            &[
                edit(b"b", None, Some(b"v")),
                add(1),
                edit(b"a", Some(b"1"), None),
            ],
        )
        .is_err(),
        "stale model compare",
    )?;
    count(a, 3)?;
    expect(
        read(a, data(), Excluded(b"a"), Unbounded, NonZeroU32::MAX)?.is_empty(),
        "failed stage exposed a row",
    )?;
    expect(
        read(b, data(), Unbounded, Unbounded, NonZeroU32::MAX)?.is_empty(),
        "dirty model read",
    )?;
    first.commit_transaction()?;
    first.begin_transaction()?;
    second.begin_transaction()?;
    put(a, &[edit(b"a", Some(b"2"), Some(b"3")), add(-1)])?;
    put(
        b,
        &[
            edit(b"a\x00", None, Some(b"new")),
            edit(b"\xff", None, Some(b"last")),
            add(2),
        ],
    )?;
    second.commit_transaction()?;
    count(a, 2)?;
    verify_counter_snapshot(first, b, &control)?;
    let restored = ModelNamespace::new([25; 16], [53; 16])
        .map_err(crate::mvcc::VersionError::into_storage_error)?;
    first.begin_transaction()?;
    a.apply(restored, ModelWrite::Stage(&[add(10)]), &control)?;
    a.apply(namespace(), ModelWrite::Retire, &control)?;
    expect(
        read(a, data(), Unbounded, Unbounded, NonZeroU32::MAX)?.is_empty(),
        "retired generation read",
    )?;
    expect_eq(
        &read(
            a,
            ModelSection {
                namespace: restored,
                ..counter()
            },
            Unbounded,
            Unbounded,
            NonZeroU32::MAX,
        )?,
        &vec![(b"count".to_vec(), 10_i64.to_be_bytes().to_vec())],
        "retirement touched a sibling generation",
    )?;
    first.rollback_transaction()?;
    verify_model_reopen(first)
}

/// The writer has a private decrement. A second session has just added two.
/// Refresh the writer while retaining the pre-refresh view across savepoint
/// rollback and commit.
fn verify_counter_snapshot(
    first: &dyn PersistentStorageBackend,
    b: &dyn ModelStore,
    control: &StorageReadControl,
) -> StorageBackendResult<()> {
    let a = model(first)?;
    let fixed = first.capture_committed_read_boundary()?;
    first.refresh_transaction_snapshot(control.cancellation())?;
    count(a, 4)?;
    let retained = || first.open_read_session_with_private_changes(&fixed, control.cancellation());
    let prior = retained()?;
    count(model(prior.backend.as_ref())?, 2)?;
    let mark = StorageSavepointId::allocate();
    first.savepoint(mark)?;
    a.apply(namespace(), ModelWrite::Stage(&[add(7)]), control)?;
    let branch = retained()?;
    count(model(branch.backend.as_ref())?, 9)?;
    count(a, 11)?;
    first.rollback_to_savepoint(mark)?;
    first.release_savepoint(mark)?;
    count(model(retained()?.backend.as_ref())?, 2)?;
    count(a, 4)?;
    first.commit_transaction()?;
    count(b, 4)?;
    count(model(prior.backend.as_ref())?, 2)?;
    count(model(branch.backend.as_ref())?, 9)?;
    Ok(())
}

/// Verify the committed image, including empty and embedded-zero keys, on a reopened database.
pub fn verify_model_reopen(backend: &dyn PersistentStorageBackend) -> StorageBackendResult<()> {
    let store = model(backend)?;
    count(store, 4)?;
    let expected: Rows = vec![
        (Vec::new(), Vec::new()),
        (b"a".to_vec(), b"3".to_vec()),
        (b"a\0".to_vec(), b"new".to_vec()),
        (b"\xff".to_vec(), b"last".to_vec()),
    ];
    let all = NonZeroU32::MAX;
    for (lower, upper, limit, range) in [
        (Unbounded, Unbounded, all, 0..4),
        (Unbounded, Excluded(&b"a"[..]), all, 0..1),
        (Included(&b"a"[..]), Included(b"a"), all, 1..2),
        (Included(b"a"), Excluded(b"\xff"), all, 1..3),
        (Excluded(b"a"), Included(b"\xff"), NonZeroU32::MIN, 2..3),
        (Excluded(b"a"), Included(b"a"), all, 0..0),
        (Included(b"\xff"), Included(b"a"), all, 0..0),
        (Included(b"absent"), Included(b"absent"), all, 0..0),
    ] {
        expect_eq(
            &read(store, data(), lower, upper, limit)?,
            &expected[range].to_vec(),
            "model range bounds or limit",
        )?;
    }
    let mut calls = 0;
    store.visit(
        ModelRead {
            section: data(),
            start: Unbounded,
            end: Unbounded,
            limit: all,
        },
        &StorageReadControl::with_limit(1 << 20),
        &mut |_, _| {
            calls += 1;
            Ok(false)
        },
    )?;
    expect(calls == 1, "model reader did not stop")
}
