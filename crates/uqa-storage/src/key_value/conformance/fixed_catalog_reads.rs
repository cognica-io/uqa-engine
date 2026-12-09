//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed committed snapshots combine exact private record keys, not payload equality.

use std::collections::BTreeMap;

use super::{expect, expect_eq};
use crate::{
    CatalogFacade, PersistentStorageSession, StorageBackendError, StorageBackendResult,
    StorageSavepointId,
};

fn rows(
    catalog: &dyn CatalogFacade,
    prefix: &str,
) -> StorageBackendResult<BTreeMap<String, String>> {
    let mut rows = BTreeMap::new();
    catalog.visit_metadata_with_prefix(prefix, &mut |key, value| {
        rows.insert(key.to_owned(), value.to_owned());
        Ok(())
    })?;
    Ok(rows)
}

/// Exercise exact physical-key histories through the paired catalog/backend capability, including provider forwarding and transaction lifetime checks.
pub fn verify_catalog_read_boundaries(
    source: &PersistentStorageSession,
) -> StorageBackendResult<()> {
    let peer = source.backend.open_session()?;
    let cancellation = uqa_core::CancellationToken::new();
    for history in ["add", "rename", "drop", "equal_payload", "unrelated"] {
        verify_history(source, &peer, &cancellation, history)?;
    }
    verify_first_successor(source, &peer)?;
    verify_read_controls(source)
}

fn verify_first_successor(
    source: &PersistentStorageSession,
    peer: &PersistentStorageSession,
) -> StorageBackendResult<()> {
    use crate::{catalog::input::CatalogInputLimits, read_control::StorageReadControl};

    let control = StorageReadControl::with_limit(1 << 20);
    let limits = CatalogInputLimits {
        maximum_key_bytes: 1024,
        maximum_value_bytes: 8192,
    };
    let replaced = "fixed-first-replacement";
    let removed = "fixed-first-deletion";
    let large = "fixed-first-large";
    for key in [replaced, removed, large] {
        source.catalog.set_metadata(key, "selected")?;
    }
    source.backend.begin_transaction()?;
    let fixed = source
        .backend
        .open_retained_read_session(control.cancellation())?;
    source.catalog.set_metadata(replaced, "private")?;
    let private = source
        .backend
        .open_retained_read_session(control.cancellation())?;
    source.backend.rollback_transaction()?;

    let following = |view: &PersistentStorageSession, key: &str| {
        view.catalog
            .following_metadata_with_control(key, limits, &control)
    };
    expect(
        following(&fixed, replaced)?.is_none(),
        "no committed replacement",
    )?;
    peer.catalog.set_metadata(replaced, "first")?;
    peer.catalog.delete_metadata(removed)?;
    peer.catalog.set_metadata(large, &"x".repeat(4096))?;
    peer.catalog.set_metadata(replaced, "second")?;
    peer.catalog.set_metadata(removed, "recreated")?;
    expect_eq(
        &following(&fixed, replaced)?.as_deref().map(String::as_str),
        &Some("first"),
        "first committed replacement survives a second write",
    )?;
    expect(
        following(&fixed, removed)?.is_none(),
        "a tombstone precedes recreation",
    )?;
    expect(
        following(&private, replaced)?.is_none(),
        "a private version has no committed successor",
    )?;
    expect_eq(
        &fixed.catalog.get_metadata(replaced)?.as_deref(),
        &Some("selected"),
        "ordinary fixed reads retain the selected value",
    )?;
    let small = CatalogInputLimits {
        maximum_value_bytes: 256,
        ..limits
    };
    expect(
        fixed
            .catalog
            .following_metadata_with_control(large, small, &control)
            .is_err(),
        "successor read enforces the requested value bound",
    )?;
    drop((fixed, private));
    expect_eq(
        &control.memory().used(),
        &0,
        "successor reads release their borrowed and owned buffers",
    )
}

fn verify_history(
    source: &PersistentStorageSession,
    peer: &PersistentStorageSession,
    cancellation: &uqa_core::CancellationToken,
    history: &str,
) -> StorageBackendResult<()> {
    let prefix = format!("fixed-catalog:{history}:");
    let original = format!("{prefix}original-key");
    let external = format!("{prefix}external-key");
    let own = format!("{prefix}own-key");
    source.catalog.set_metadata(&original, "original")?;
    source.backend.begin_transaction()?;
    let boundary = source.backend.capture_committed_read_boundary()?;
    peer.backend.begin_transaction()?;
    if history != "unrelated" {
        peer.catalog.delete_metadata(&original)?;
    }
    peer.catalog.set_metadata(
        &external,
        if history == "equal_payload" {
            "original"
        } else {
            "external"
        },
    )?;
    peer.backend.commit_transaction()?;
    source.backend.refresh_transaction_snapshot(cancellation)?;
    let savepoint = StorageSavepointId::allocate();
    source.backend.savepoint(savepoint)?;
    match history {
        "rename" | "equal_payload" | "drop" => source.catalog.delete_metadata(&external)?,
        "unrelated" => source.catalog.delete_metadata(&original)?,
        _ => {}
    }
    if history != "drop" {
        source.catalog.set_metadata(&own, "own")?;
    }
    let mut expected = BTreeMap::new();
    if history != "unrelated" {
        expected.insert(original.clone(), "original".into());
    }
    if history != "drop" {
        expected.insert(own, "own".into());
    }
    let retained = source
        .backend
        .open_read_session_with_private_changes(&boundary, cancellation)?;
    expect_eq(
        &rows(&*retained.catalog, &prefix)?,
        &expected,
        "fixed base plus exact current private keys",
    )?;
    expect(
        retained.catalog.set_metadata("forbidden", "write").is_err(),
        "composed reader cannot publish",
    )?;
    expect(
        peer.backend
            .open_read_session_with_private_changes(&boundary, cancellation)
            .is_err(),
        "foreign session cannot attach private changes",
    )?;
    source.backend.rollback_to_savepoint(savepoint)?;
    let restored = source
        .backend
        .open_read_session_with_private_changes(&boundary, cancellation)?;
    expect_eq(
        &rows(&*restored.catalog, &prefix)?,
        &BTreeMap::from([(original.clone(), "original".into())]),
        "savepoint restores private root without advancing the fixed base",
    )?;
    expect_eq(
        &rows(&*retained.catalog, &prefix)?,
        &expected,
        "existing reader retains its discarded private branch",
    )?;
    source.backend.commit_transaction()?;
    let current = rows(&*source.catalog, &prefix)?;
    expect(
        current.contains_key(&external),
        "ordinary current catalog sees the peer commit",
    )?;
    expect_eq(
        &current.contains_key(&original),
        &(history == "unrelated"),
        "ordinary current catalog retains its actual original key",
    )?;
    verify_completed_source(source, &boundary, cancellation)?;
    let nested = retained.backend.open_retained_read_session(cancellation)?;
    drop(retained);
    expect_eq(
        &rows(&*nested.catalog, &prefix)?,
        &expected,
        "nested reader survives source completion and intermediate owner drop",
    )
}

fn verify_completed_source(
    source: &PersistentStorageSession,
    boundary: &crate::mvcc::CommittedReadBoundary,
    cancellation: &uqa_core::CancellationToken,
) -> StorageBackendResult<()> {
    expect(
        source
            .backend
            .open_read_session_with_private_changes(boundary, cancellation)
            .is_err(),
        "completed transaction cannot attach new private changes",
    )?;
    source.backend.begin_transaction()?;
    expect(
        source
            .backend
            .open_read_session_with_private_changes(boundary, cancellation)
            .is_err(),
        "new transaction at the same committed sequence cannot reuse an earlier boundary",
    )?;
    source.backend.rollback_transaction()
}

fn verify_read_controls(source: &PersistentStorageSession) -> StorageBackendResult<()> {
    let cancellation = uqa_core::CancellationToken::new();
    source.backend.begin_transaction()?;
    let control = source
        .backend
        .retention_control()
        .ok_or_else(|| StorageBackendError::Other("missing retention control".into()))?;
    let reservation = control
        .memory()
        .reserve(control.memory().limit() - control.memory().used())?;
    expect(
        matches!(
            source.backend.capture_committed_read_boundary(),
            Err(StorageBackendError::Memory(_))
        ),
        "boundary retention uses the original exhausted allowance",
    )?;
    drop(reservation);
    let boundary = source.backend.capture_committed_read_boundary()?;
    cancellation.cancel();
    expect(
        matches!(
            source
                .backend
                .open_read_session_with_private_changes(&boundary, &cancellation),
            Err(StorageBackendError::Cancelled(_))
        ),
        "cancelled capture keeps its typed error",
    )?;
    cancellation.reset();
    source
        .backend
        .open_read_session_with_private_changes(&boundary, &cancellation)?;
    source.backend.rollback_transaction()?;
    Ok(())
}
