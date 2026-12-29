//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Uniform byte-file abstraction for compressed main files and plain auxiliaries.

use super::{
    c_int, ffi, fs, invalid_data, usize_to_u64, ContainerFile, OpenOptions, OpenOptionsEntry,
    OpenScope, Path, PlainFile, Read, Seek, SeekFrom, VFSFile, Write,
};

impl VFSFile {
    pub(super) fn open(
        path: impl Into<super::data_file::DataFilePath>,
        options: OpenOptionsEntry,
        flags: c_int,
        read_only: bool,
        scope: OpenScope,
    ) -> std::io::Result<Self> {
        let path = path.into();
        if options.key.is_none() && should_store_plain(flags) {
            PlainFile::open(path, read_only, flags & ffi::SQLITE_OPEN_CREATE != 0).map(Self::Plain)
        } else {
            let live_anchor =
                (flags & ffi::SQLITE_OPEN_MAIN_DB != 0).then(|| options.live_anchor.clone());
            let current = live_anchor
                .as_ref()
                .map(|anchor| anchor.read())
                .transpose()
                .map_err(|_| invalid_data("compressed container anchor poisoned"))?;
            let initial_anchor = if matches!(scope, OpenScope::Registration)
                && flags & ffi::SQLITE_OPEN_MAIN_DB != 0
            {
                options.trusted_anchor
            } else {
                None
            };
            let mut file = ContainerFile::open(path, options)?;
            if let Some(trusted) = initial_anchor {
                file.require_trusted_anchor(trusted)?;
            }
            if let Some(Some(trusted)) = current.as_deref() {
                file.require_trusted_anchor(*trusted)?;
            }
            drop(current);
            file.live_anchor = live_anchor;
            Ok(Self::Compressed(Box::new(file)))
        }
    }

    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Compressed(file) => &file.path,
            Self::Plain(file) => &file.path,
        }
    }

    /// Closing or unlocking publishes outstanding changes. An explicit `SQLite` `xSync`
    /// always reaches the file, even if this handle has made no further changes.
    pub(super) fn flush_pending(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(file) if file.synchronized => Ok(()),
            _ => self.flush(),
        }
    }

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Compressed(file) => file.flush(),
            Self::Plain(file) => file.flush(),
        }
    }

    pub(super) fn refresh_committed_state(&mut self) -> std::io::Result<()> {
        match self {
            Self::Compressed(file) => file.refresh_committed_state(),
            Self::Plain(_) => Ok(()),
        }
    }

    pub(super) fn read_at(&mut self, offset: usize, dest: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Compressed(file) => file.read_at(offset, dest),
            Self::Plain(file) => file.read_at(offset, dest),
        }
    }

    pub(super) fn write_at(&mut self, offset: usize, source: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Compressed(file) => file.write_at(offset, source),
            Self::Plain(file) => file.write_at(offset, source),
        }
    }

    pub(super) fn truncate_to(&mut self, size: usize) -> std::io::Result<()> {
        match self {
            Self::Compressed(file) => file.truncate_to(size),
            Self::Plain(file) => file.truncate_to(size),
        }
    }

    pub(super) fn size(&self) -> std::io::Result<usize> {
        match self {
            Self::Compressed(file) => Ok(file.logical_len),
            Self::Plain(file) => file.size(),
        }
    }
}

impl PlainFile {
    pub(super) fn open(
        path: super::data_file::DataFilePath,
        read_only: bool,
        create: bool,
    ) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.read(true);
        if !read_only {
            options.write(true);
            if create {
                options.create(true);
            }
        }
        let file = super::ContainerDataFile::new(options.open(&path)?, &path);
        Ok(Self {
            path,
            file,
            synchronized: false,
        })
    }

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        self.synchronized = false;
        let mut cursor = self.file.cursor();
        cursor.flush()?;
        #[cfg(test)]
        super::tests::journal::before_sync()?;
        cursor.sync_all()?;
        self.synchronized = true;
        Ok(())
    }

    pub(super) fn read_at(&mut self, offset: usize, dest: &mut [u8]) -> std::io::Result<usize> {
        let offset = usize_to_u64(offset, "plain-file read offset")?;
        let mut cursor = self.file.cursor();
        cursor.seek(SeekFrom::Start(offset))?;
        let mut read = 0;
        while read < dest.len() {
            let n = cursor.read(&mut dest[read..])?;
            if n == 0 {
                break;
            }
            read += n;
        }
        dest[read..].fill(0);
        Ok(read)
    }

    pub(super) fn write_at(&mut self, offset: usize, source: &[u8]) -> std::io::Result<()> {
        let offset = usize_to_u64(offset, "plain-file write offset")?;
        let mut cursor = self.file.cursor();
        cursor.seek(SeekFrom::Start(offset))?;
        // A failed write_all can still have changed a prefix.
        self.synchronized = false;
        cursor.write_all(source)
    }

    pub(super) fn truncate_to(&mut self, size: usize) -> std::io::Result<()> {
        let size = usize_to_u64(size, "plain-file truncate size")?;
        self.synchronized = false;
        self.file.cursor().set_len(size)
    }

    pub(super) fn size(&self) -> std::io::Result<usize> {
        usize::try_from(self.file.cursor().metadata()?.len())
            .map_err(|_| invalid_data("plain file too large"))
    }
}

fn should_store_plain(flags: c_int) -> bool {
    let auxiliary_flags = ffi::SQLITE_OPEN_MAIN_JOURNAL
        | ffi::SQLITE_OPEN_TEMP_JOURNAL
        | ffi::SQLITE_OPEN_SUBJOURNAL
        | ffi::SQLITE_OPEN_SUPER_JOURNAL
        | ffi::SQLITE_OPEN_WAL;
    flags & auxiliary_flags != 0
}
