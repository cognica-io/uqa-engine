//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe positioned database-file transfers at redb's public storage boundary. The native file backend owns locking, positioning and durability.

use redb::{backends::FileBackend, Builder, Database, DatabaseError, StorageBackend};
use std::{
    fs::OpenOptions,
    io,
    path::{Path, PathBuf},
};
use uqa_storage::file_io::{DatabaseFileIO, FileOperation};

#[derive(Clone, Copy)]
pub(super) enum OpenMode {
    Existing,
    Create,
}

pub(super) fn open(
    builder: &Builder,
    path: &Path,
    mode: OpenMode,
) -> Result<(Database, PathBuf), DatabaseError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(matches!(mode, OpenMode::Create))
        .truncate(false)
        .open(path)?;
    let file = FileBackend::new(file)?;
    // create_with_backend also accepts an empty file. An existing backup must contain a redb database before any restore mutation.
    if matches!(mode, OpenMode::Existing) && file.len()? == 0 {
        return Err(io::Error::from(io::ErrorKind::InvalidData).into());
    }
    let io = DatabaseFileIO::open(path).map_err(io::Error::other)?;
    let identity = io.path().to_owned();
    let database = builder.create_with_backend(DatabaseFile { file, io })?;
    Ok((database, identity))
}

#[derive(Debug)]
struct DatabaseFile {
    file: FileBackend,
    io: DatabaseFileIO,
}

impl StorageBackend for DatabaseFile {
    fn len(&self) -> io::Result<u64> {
        self.file.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        let length = out.len();
        self.io
            .transfer(FileOperation::Read, offset, length, || {
                self.file.read(offset, out).map(|()| length)
            })
            .map(|_| ())
    }

    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.io
            .transfer(FileOperation::Write, offset, data.len(), || {
                self.file.write(offset, data).map(|()| data.len())
            })
            .map(|_| ())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.file.sync_data()
    }

    fn close(&self) -> io::Result<()> {
        self.file.close()
    }
}
