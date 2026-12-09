//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe native container bytes before decompression or after compression. Retained chunk offsets belong to the open descriptor across replacement of its pathname.

use std::{
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use uqa_storage::file_io::{DatabaseFileIO, FileOperation};

/// A physical path and the database whose VFS opened it. The association survives reopen and descriptor replacement.
#[derive(Clone, Debug)]
pub(super) struct DataFilePath {
    native: PathBuf,
    requests: Option<DatabaseFileIO>,
}

impl DataFilePath {
    pub(super) fn new(native: PathBuf, requests: Option<DatabaseFileIO>) -> Self {
        Self { native, requests }
    }
}

impl From<PathBuf> for DataFilePath {
    fn from(native: PathBuf) -> Self {
        let requests = DatabaseFileIO::open(&native).ok();
        Self::new(native, requests)
    }
}

impl AsRef<Path> for DataFilePath {
    fn as_ref(&self) -> &Path {
        &self.native
    }
}

impl std::ops::Deref for DataFilePath {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.native
    }
}

#[derive(Debug)]
pub(super) struct ContainerDataFile {
    file: File,
    requests: Option<DatabaseFileIO>,
}

impl ContainerDataFile {
    pub(super) fn new(file: File, path: &DataFilePath) -> Self {
        Self {
            file,
            requests: path.requests.clone(),
        }
    }

    pub(super) fn cursor(&self) -> ContainerFileCursor<'_> {
        ContainerFileCursor {
            file: &self.file,
            requests: self.requests.clone(),
            position: None,
        }
    }

    pub(super) fn replacement_cursor(&self, temporary: &Path) -> ContainerFileCursor<'_> {
        ContainerFileCursor {
            file: &self.file,
            requests: self
                .requests
                .as_ref()
                .and_then(|database| database.related_file(temporary).ok()),
            position: None,
        }
    }
}

/// Container access is serialized by the VFS. A cursor borrows the same descriptor throughout a scan or append and derives its position from successful seeks and actual transfer counts.
pub(super) struct ContainerFileCursor<'a> {
    file: &'a File,
    requests: Option<DatabaseFileIO>,
    position: Option<u64>,
}

impl ContainerFileCursor<'_> {
    pub(super) fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }

    pub(super) fn set_len(&self, length: u64) -> io::Result<()> {
        self.file.set_len(length)
    }

    pub(super) fn sync_all(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn transfer(
        &mut self,
        operation: FileOperation,
        length: usize,
        perform: impl FnOnce(&mut &File) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let Some(requests) = &self.requests else {
            return perform(&mut self.file);
        };
        let offset = match self.position {
            Some(offset) => offset,
            None => self.file.stream_position()?,
        };
        let result = requests.transfer(operation, offset, length, || perform(&mut self.file));
        self.position = result
            .as_ref()
            .ok()
            .and_then(|&count| offset.checked_add(u64::try_from(count).ok()?));
        result
    }
}

impl Seek for ContainerFileCursor<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let result = self.file.seek(position);
        self.position = result.as_ref().ok().copied();
        result
    }
}

impl Read for ContainerFileCursor<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.transfer(FileOperation::Read, bytes.len(), |file| file.read(bytes))
    }
}

impl Write for ContainerFileCursor<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.transfer(FileOperation::Write, bytes.len(), |file| file.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
