//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Publish,
    Drop,
    Cancel,
    RefuseCommit,
}

fn two_chunks() -> usize {
    usize::from(RecordImageImportProgress::MAX_CHUNK_ROWS) + 1
}

// Leave space for keys and metadata alongside two values. Three values
// alone must exceed the transaction's byte allowance.
fn large_value() -> usize {
    usize::try_from(RecordImageImportProgress::MAX_CHUNK_BYTES * 3 / 8).unwrap()
}

#[rstest::rstest]
#[case::short(3, 64, 1, Outcome::Publish)]
#[case::row_bound(two_chunks(), 64, 2, Outcome::Publish)]
#[case::byte_bound(3, large_value(), 2, Outcome::Publish)]
#[case::drop_second_chunk(two_chunks(), 64, 1, Outcome::Drop)]
#[case::cancel_second_chunk(two_chunks(), 64, 1, Outcome::Cancel)]
#[case::refuse_second_commit(two_chunks(), 64, 2, Outcome::RefuseCommit)]
fn native_backup_import_bounds_private_projection_transactions(
    #[case] count: usize,
    #[case] size: usize,
    #[case] expected: usize,
    #[case] outcome: Outcome,
) {
    let directory = tempfile::tempdir().unwrap();
    let control = StorageReadControl::with_limit(16 << 20);
    let connection = ManagedConnection::open_in_memory().unwrap();
    let provider = SQLiteStorageProvider::new(connection);
    let session = provider.open_session().unwrap();
    let value = "a".repeat(size);
    for index in 0..count {
        session
            .catalog
            .set_metadata(&format!("row-{index}"), &value)
            .unwrap();
    }
    let (repository, root) = capture(&provider, &directory.path().join("backup"), &control);
    let lease = repository.open_backup(root.backup(), &control).unwrap();
    let request = DatabaseRestore::new(root.cut().source).unwrap();
    let destination = directory.path().join("destination");
    empty(&destination);
    let mut import =
        SQLiteNativeBackupImport::new(&destination, lease, request, options(2), &control).unwrap();
    while !matches!(import.state, State::Projecting { .. }) {
        assert_eq!(import.advance().unwrap(), SQLiteBackupImportStep::Pending);
    }
    let records = import.imported_records();
    assert!(records >= count as u64);
    let commits = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&commits);
    import
        .connection
        .as_ref()
        .unwrap()
        .physical()
        .unwrap()
        .commit_hook(Some(move || {
            let previous = observed.fetch_add(1, Ordering::Relaxed);
            outcome == Outcome::RefuseCommit && previous == 1
        }))
        .unwrap();
    while matches!(import.state, State::Projecting { .. }) {
        let result = import.advance();
        assert_eq!(import.imported_records(), records);
        if matches!(import.state, State::Failed) {
            assert_eq!(outcome, Outcome::RefuseCommit);
            assert!(matches!(result, Err(BackupError::Storage(_))), "{result:?}");
            break;
        }
        assert_eq!(result.unwrap(), SQLiteBackupImportStep::Pending);
        if commits.load(Ordering::Relaxed) == 1
            && matches!(outcome, Outcome::Drop | Outcome::Cancel)
        {
            assert!(matches!(import.state, State::Projecting { .. }));
            assert!(!import
                .connection
                .as_ref()
                .unwrap()
                .physical()
                .unwrap()
                .is_autocommit());
            if outcome == Outcome::Cancel {
                control.cancellation().cancel();
                assert!(matches!(import.advance(), Err(BackupError::Cancelled(_))));
            }
            break;
        }
    }
    assert_eq!(commits.load(Ordering::Relaxed), expected);
    if outcome != Outcome::Publish {
        if outcome != Outcome::Drop {
            assert!(matches!(import.advance(), Err(BackupError::Finished)));
        }
        drop(import);
        assert_eq!(commits.load(Ordering::Relaxed), expected);
        assert_eq!(control.memory().used(), 0);
        assert!(open(&destination, 2).is_err());
        let recovery = StorageReadControl::with_limit(16 << 20);
        assert!(SQLiteNativeBackupImport::recover(
            &destination,
            root,
            request,
            options(2),
            &recovery
        )
        .is_err());
        return;
    }
    assert!(matches!(import.state, State::Publishing { .. }));
    assert!(import
        .connection
        .as_ref()
        .unwrap()
        .physical()
        .unwrap()
        .is_autocommit());
    complete(&mut import);
    assert_eq!(control.memory().used(), 0);
    let restored = SQLiteStorageProvider::new(open(&destination, 2).unwrap());
    let session = restored.open_session().unwrap();
    for index in 0..count {
        assert_eq!(
            session
                .catalog
                .get_metadata(&format!("row-{index}"))
                .unwrap()
                .as_ref(),
            Some(&value)
        );
    }
}
