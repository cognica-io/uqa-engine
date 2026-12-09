//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{access::Access, read, Writer, RECORD_BYTES};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uqa_core::{
    io_usage::active::{
        ActiveFileIO, FileIOState, FileObservationError, FileOperation, FileResult, FileTransfer,
        FileTransferFlags,
    },
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

fn secondary_path() -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(b"backup-\xff.tmp".to_vec()))
    }
    #[cfg(windows)]
    {
        PathBuf::from("backup-\u{1f40b}.tmp")
    }
}

fn submitted(generation: u64, path: Arc<Path>) -> ActiveFileIO {
    ActiveFileIO {
        id: 3,
        generation,
        pid: Some(91),
        state: FileIOState::Defined,
        transfer: Some(FileTransfer {
            path,
            offset: 712,
            length: 32,
            operation: FileOperation::Write,
            handle_data_len: 0,
            flags: FileTransferFlags {
                synchronous: true,
                local_memory: true,
                buffered: true,
            },
        }),
    }
}

#[test]
fn both_publication_methods_preserve_native_paths_outcomes_and_observer_limits() {
    let database: Arc<Path> = Arc::from(Path::new("main.db"));
    let secondary: Arc<Path> = secondary_path().into();
    for positioned in [false, true] {
        let data = tempfile::NamedTempFile::new().unwrap();
        let lease = tempfile::NamedTempFile::new().unwrap();
        lease.as_file().lock().unwrap();
        let owner = lease.reopen().unwrap();
        let mut writer = Writer::claim(data.reopen().unwrap(), database.clone()).unwrap();
        if positioned {
            writer.access = Access::Positioned;
            writer.access.record_mode(&writer.file).unwrap();
        }
        let mut row = submitted(writer.first_generation(), secondary.clone());
        writer.publish(&row).unwrap();
        let budget = MemoryBudget::new(4096);
        let cancel = CancellationToken::new();
        let control = ProductionControl::new(&budget, &cancel, &cancel);
        for state in [
            FileIOState::Defined,
            FileIOState::Submitted,
            FileIOState::CompletedIO(12),
            FileIOState::CompletedShared(12, FileResult::Partial),
            FileIOState::CompletedLocal(-5, FileResult::Error),
        ] {
            row.state = state;
            writer.publish(&row).unwrap();
            let observed = read(data.as_file(), &owner, &database, row.id, &control)
                .unwrap()
                .unwrap()
                .into_parts()
                .0;
            assert_eq!(observed.state, state);
            assert_eq!(observed.pid, row.pid);
            assert_eq!(observed.transfer.unwrap().path, secondary);
        }
        let small = MemoryBudget::new(1);
        let low = ProductionControl::new(&small, &cancel, &cancel);
        assert!(matches!(
            read(data.as_file(), &owner, &database, row.id, &low),
            Err(FileObservationError::Retention(_))
        ));
        cancel.cancel();
        assert!(matches!(
            read(data.as_file(), &owner, &database, row.id, &control),
            Err(FileObservationError::Retention(_))
        ));
        writer.clear().unwrap();
        assert!(read(
            data.as_file(),
            &owner,
            &database,
            row.id,
            &ProductionControl::uncontrolled()
        )
        .unwrap()
        .is_none());
        drop(writer);
        assert_eq!(
            data.as_file().metadata().unwrap().len(),
            RECORD_BYTES as u64
        );
    }
}

#[test]
fn an_owner_reclaims_an_interrupted_first_allocation_and_advances_the_last_generation() {
    let data = tempfile::NamedTempFile::new().unwrap();
    data.as_file().set_len(3).unwrap();
    let database: Arc<Path> = Arc::from(Path::new("database"));
    let mut first = Writer::claim(data.reopen().unwrap(), database.clone()).unwrap();
    assert_eq!(first.first_generation(), 0);
    let row = submitted(19, database.clone());
    first.publish(&row).unwrap();
    drop(first);
    let second = Writer::claim(data.reopen().unwrap(), database).unwrap();
    assert_eq!(second.first_generation(), 20);
}

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    target_has_atomic = "64"
))]
#[test]
fn a_process_that_exits_during_definition_leaves_no_visible_request() {
    use super::Field;
    use crate::native_file::write_all_at;
    let data = tempfile::NamedTempFile::new().unwrap();
    let lease = tempfile::NamedTempFile::new().unwrap();
    let database: Arc<Path> = Arc::from(Path::new("main.db"));
    let writer = Writer::claim(data.reopen().unwrap(), database.clone()).unwrap();
    if writer.access.positioned() {
        return; // This filesystem uses positioned publication.
    }
    drop(writer);
    // No current owner or mapped reader. Recreate the last word a process left before exiting inside its publication.
    write_all_at(
        data.as_file(),
        &1u64.to_ne_bytes(),
        Field::Revision.offset(),
    )
    .unwrap();
    assert!(read(
        data.as_file(),
        lease.as_file(),
        &database,
        0,
        &ProductionControl::uncontrolled()
    )
    .unwrap()
    .is_none());
}

#[test]
fn positioned_observer_honors_cancellation_while_the_writer_locks_the_record() {
    let data = tempfile::NamedTempFile::new().unwrap();
    let reader = data.reopen().unwrap();
    let lease = tempfile::tempfile().unwrap();
    let database: Arc<Path> = Arc::from(Path::new("main.db"));
    let mut writer = Writer::claim(data.reopen().unwrap(), database.clone()).unwrap();
    writer.access = Access::Positioned;
    writer.access.record_mode(&writer.file).unwrap();
    let row = submitted(writer.first_generation(), database.clone());
    writer.publish(&row).unwrap();

    let locked = super::Lock::exclusive(&writer.file).unwrap();
    let budget = MemoryBudget::new(4096);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let control = ProductionControl::new(&budget, &cancel, &cancel);
    assert!(matches!(
        read(&reader, &lease, &database, row.id, &control),
        Err(FileObservationError::Retention(_))
    ));
    drop(locked);
    let observed = read(
        &reader,
        &lease,
        &database,
        row.id,
        &ProductionControl::uncontrolled(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(observed.state, row.state);
}

#[test]
fn a_truncated_native_path_is_a_reported_io_error() {
    let data = tempfile::NamedTempFile::new().unwrap();
    let owner = tempfile::tempfile().unwrap();
    let database: Arc<Path> = Arc::from(Path::new("main.db"));
    let mut writer = Writer::claim(data.reopen().unwrap(), database.clone()).unwrap();
    writer.access = Access::Positioned;
    writer.access.record_mode(&writer.file).unwrap();
    let row = submitted(1, secondary_path().into());
    writer.publish(&row).unwrap();
    data.as_file().set_len(RECORD_BYTES as u64).unwrap();
    assert!(
        matches!(read(data.as_file(), &owner, &database, 3, &ProductionControl::uncontrolled()), Err(FileObservationError::Native(e)) if e.kind() == std::io::ErrorKind::InvalidData)
    );
}
