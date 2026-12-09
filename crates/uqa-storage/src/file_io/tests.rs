//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{DatabaseFileIO, FileOperation};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    sync::mpsc::sync_channel,
};
use uqa_core::{
    io_usage::{
        active::{ActiveIORegistry, FileIOState},
        IOContext,
    },
    memory::ProductionControl,
};

#[test]
fn file_requests_publish_the_real_extent_then_recycle_after_success_and_error() {
    let mut database = tempfile::NamedTempFile::new().unwrap();
    database.write_all(b"abcdefgh").unwrap();
    let file_io = DatabaseFileIO::open(database.path()).unwrap();
    let registry = &file_io.registry;
    let context = IOContext::default().with_backend(Some(registry.backend(41)));
    let snapshot = || {
        registry
            .snapshot(&ProductionControl::uncontrolled())
            .unwrap()
            .into_parts()
            .0
    };
    let (issued, submitted) = sync_channel(0);
    let (resume, released) = sync_channel(0);
    let (first_id, generation) = std::thread::scope(|scope| {
        let mut file = database.reopen().unwrap();
        file.seek(SeekFrom::Start(3)).unwrap();
        let io = &file_io;
        let thread_context = context.clone();
        let worker = scope.spawn(move || {
            let _binding = thread_context.enter();
            let mut output = [0; 4];
            let count = io
                .transfer(FileOperation::Read, 3, output.len(), || {
                    issued.send(()).unwrap();
                    released.recv().unwrap();
                    file.read(&mut output)
                })
                .unwrap();
            (count, output)
        });
        submitted.recv().unwrap();
        let rows = snapshot();
        let [row] = rows.as_slice() else {
            panic!("one outstanding read: {rows:?}")
        };
        assert_eq!(row.pid, Some(41));
        assert_eq!(row.state, FileIOState::Submitted);
        let transfer = row.transfer.as_ref().unwrap();
        assert_eq!(transfer.operation, FileOperation::Read);
        assert_eq!((transfer.offset, transfer.length), (3, 4));
        assert_eq!(
            transfer.path.as_ref(),
            database.path().canonicalize().unwrap()
        );
        resume.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), (4, *b"defg"));
        (row.id, row.generation)
    });
    assert!(snapshot().is_empty());

    let _binding = context.enter();
    let mut read_only = std::fs::File::open(database.path()).unwrap();
    let error = file_io
        .transfer(FileOperation::Write, 0, 4, || {
            let rows = snapshot();
            let [row] = rows.as_slice() else {
                panic!("one outstanding write: {rows:?}")
            };
            assert_eq!((row.id, row.generation), (first_id, generation + 1));
            assert_eq!(
                row.transfer.as_ref().unwrap().operation,
                FileOperation::Write
            );
            read_only.write(b"fail")
        })
        .unwrap_err();
    assert!(error.raw_os_error().is_some());
    assert!(snapshot().is_empty());
}

#[test]
fn independent_database_scopes_and_unwinding_release_only_the_owning_handle() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let other_file = tempfile::NamedTempFile::new().unwrap();
    let io = DatabaseFileIO::open(file.path()).unwrap();
    let other_io = DatabaseFileIO::open(other_file.path()).unwrap();
    let first = &io.registry;
    let second = &other_io.registry;
    let snapshot = |registry: &ActiveIORegistry| {
        registry
            .snapshot(&ProductionControl::uncontrolled())
            .unwrap()
            .into_parts()
            .0
    };
    let _first = IOContext::default()
        .with_backend(Some(first.backend(10)))
        .enter();
    io.transfer(FileOperation::Read, 0, 1, || {
        // A file opened by a nested provider still belongs to its own database, including when the surrounding SQL session belongs to a different one.
        other_io.transfer(FileOperation::Read, 0, 1, || {
            assert_eq!(snapshot(first)[0].pid, Some(10));
            assert_eq!(snapshot(second)[0].pid, None);
            std::fs::File::open(other_file.path())?.read(&mut [0; 1])
        })?;
        let _second = IOContext::default()
            .with_backend(Some(second.backend(20)))
            .enter();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            other_io.transfer(FileOperation::Read, 0, 1, || {
                assert_eq!(snapshot(first)[0].pid, Some(10));
                assert_eq!(snapshot(second)[0].pid, Some(20));
                panic!("interrupt a physical file request")
            })
        }));
        assert!(unwound.is_err());
        assert!(snapshot(second).is_empty());
        assert_eq!(snapshot(first).len(), 1);
        std::fs::File::open(file.path())?.read(&mut [0; 1])
    })
    .unwrap();
    assert!(snapshot(first).is_empty());
}

#[cfg(unix)]
#[test]
fn database_symlinks_share_slots_before_and_after_creation() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("database");
    let link = directory.path().join("alias");
    std::os::unix::fs::symlink("database", &link).unwrap();
    let pending = DatabaseFileIO::open(&link).unwrap();
    let mut file = std::fs::File::create(&database).unwrap();
    let opened = DatabaseFileIO::open(&database).unwrap();
    opened
        .transfer(FileOperation::Write, 0, 1, || {
            let (rows, _memory) = pending
                .registry
                .snapshot(&ProductionControl::uncontrolled())
                .unwrap()
                .into_parts();
            let [row] = rows.as_slice() else {
                panic!("one active write through the database identity")
            };
            assert_eq!(row.pid, None);
            assert_eq!(
                row.transfer.as_ref().unwrap().path.as_ref(),
                database.canonicalize().unwrap()
            );
            file.write(b"x")
        })
        .unwrap();
    assert!(pending
        .registry
        .snapshot(&ProductionControl::uncontrolled())
        .unwrap()
        .into_parts()
        .0
        .is_empty());
}
