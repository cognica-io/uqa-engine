//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn retained_completion_reads_the_exact_terminal_receipt_until_its_lease_is_released() {
    let backend = FaultBackend::default();
    let store = RedbRecordStore::new(Arc::new(
        Database::builder()
            .create_with_backend(backend.clone())
            .unwrap(),
    ))
    .unwrap();
    let control = StorageReadControl::with_limit(1 << 20);
    for commit in [false, true] {
        let owner = store.allocate_managed_transaction(&control).unwrap();
        let id = owner.transaction();
        let aborted = ReceiptAcknowledgement::Aborted(id);
        assert!(matches!(
            store.acknowledge_retained_transaction(&owner, aborted, &control),
            Err(VersionError::TransactionSealed)
        ));
        let acknowledgement = if commit {
            let receipt = store.commit(id, &empty(&control), &control).unwrap();
            let altered = CommitReceipt {
                fingerprint: [1; 32],
                ..receipt
            };
            let mismatch = store.acknowledge_retained_transaction(
                &owner,
                ReceiptAcknowledgement::Committed(altered),
                &control,
            );
            assert!(
                matches!(mismatch, Err(VersionError::AlreadyCommitted(actual)) if actual == receipt)
            );
            ReceiptAcknowledgement::Committed(receipt)
        } else {
            store.abort(id, &control).unwrap();
            aborted
        };
        let expected = store.commit_status(id, &control).unwrap();
        let before = backend.write_counts();
        for _ in 0..2 {
            store
                .acknowledge_retained_transaction(&owner, acknowledgement, &control)
                .unwrap();
        }
        assert_eq!(backend.write_counts(), before);
        assert_eq!(store.reclaim_transaction_receipts(&control).unwrap(), 0);
        assert_eq!(store.commit_status(id, &control).unwrap(), expected);
        drop(owner);
        assert_eq!(store.reclaim_transaction_receipts(&control).unwrap(), 1);
        assert_eq!(
            store.commit_status(id, &control).unwrap(),
            CommitStatus::Unknown
        );
    }
}

#[test]
fn manual_receipts_keep_durable_acknowledgement_even_with_a_matching_lease() {
    let backend = FaultBackend::default();
    let store = RedbRecordStore::new(Arc::new(
        Database::builder()
            .create_with_backend(backend.clone())
            .unwrap(),
    ))
    .unwrap();
    let control = StorageReadControl::with_limit(1 << 20);
    let id = store.allocate_transaction(&control).unwrap();
    store.abort(id, &control).unwrap();
    let acknowledgement = ReceiptAcknowledgement::Aborted(id);
    let owner = store
        .receipts
        .with_admission(&store.history.database, &control, |leases| {
            RetainedTransactionAllocation::retain(
                id,
                leases.retain(uqa_storage::mvcc::receipt_lease_id(id), &control)?,
            )
        })
        .unwrap();
    let other = store.allocate_managed_transaction(&control).unwrap();
    let before = backend.write_counts();
    assert!(matches!(
        store.acknowledge_retained_transaction(&other, acknowledgement, &control),
        Err(VersionError::InvalidEncoding(
            "receipt acknowledgement owner mismatch"
        ))
    ));
    assert!(matches!(
        memory().acknowledge_retained_transaction(&owner, acknowledgement, &control),
        Err(VersionError::WrongDatabase)
    ));
    let cancelled = StorageReadControl::with_limit(1 << 20);
    cancelled.cancellation().cancel();
    assert!(store
        .acknowledge_retained_transaction(&owner, acknowledgement, &cancelled)
        .is_err());
    assert_eq!(backend.write_counts(), before);
    store
        .acknowledge_retained_transaction(&owner, acknowledgement, &control)
        .unwrap();
    let (writes, syncs) = backend.write_counts();
    assert!(writes > before.0 && syncs > before.1);
    assert_eq!(store.reclaim_transaction_receipts(&control).unwrap(), 1);
}
