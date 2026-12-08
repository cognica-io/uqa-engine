//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{DatabaseFileIO, FileOperation};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    sync::{mpsc::sync_channel, Arc},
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
    let file_io = DatabaseFileIO::new(database.path());
    let registry = Arc::new(ActiveIORegistry::default());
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
        assert_eq!(row.pid, 41);
        assert_eq!(row.state, FileIOState::Submitted);
        let transfer = row.transfer.as_ref().unwrap();
        assert_eq!(transfer.operation, FileOperation::Read);
        assert_eq!((transfer.offset, transfer.length), (3, 4));
        assert_eq!(transfer.path.as_ref(), database.path());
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
    let io = DatabaseFileIO::new(file.path());
    let first = Arc::new(ActiveIORegistry::default());
    let second = Arc::new(ActiveIORegistry::default());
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
        let _second = IOContext::default()
            .with_backend(Some(second.backend(20)))
            .enter();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            io.transfer(FileOperation::Read, 0, 1, || {
                assert_eq!(snapshot(&first)[0].pid, 10);
                assert_eq!(snapshot(&second)[0].pid, 20);
                panic!("interrupt a physical file request")
            })
        }));
        assert!(unwound.is_err());
        assert!(snapshot(&second).is_empty());
        assert_eq!(snapshot(&first).len(), 1);
        std::fs::File::open(file.path())?.read(&mut [0; 1])
    })
    .unwrap();
    assert!(snapshot(&first).is_empty());
}
