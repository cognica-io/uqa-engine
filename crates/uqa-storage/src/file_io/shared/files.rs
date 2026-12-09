//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A private database directory for transient slot records. The allocator and lifetime files contain no request bytes, so their OS locks do not prevent positioned reads on Windows.

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, DirBuilder, OpenOptions};
use std::{
    fs::{File, TryLockError},
    io,
    path::Path,
    time::Duration,
};
use uqa_core::{io_usage::active::FileObservationError, memory::ProductionControl};

pub(super) fn directory(database: &Path, create: bool) -> io::Result<Option<Dir>> {
    let parent = database
        .parent()
        .ok_or_else(|| io::Error::other("database has no parent directory"))?;
    let mut name = database
        .file_name()
        .ok_or_else(|| io::Error::other("database has no filename"))?
        .to_owned();
    name.push(".uqa-aios");
    let parent = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
    match parent.open_dir_nofollow(&name) {
        Ok(directory) => return Ok(Some(directory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if !create {
        return Ok(None);
    }
    let builder = DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use cap_std::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    if let Err(error) = parent.create_dir_with(&name, &builder) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    parent.open_dir_nofollow(name).map(Some)
}

pub(super) fn open(directory: &Dir, name: &str, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NONBLOCK);
    }
    options
        .read(true)
        .write(true)
        .create(create)
        .follow(FollowSymlinks::No);
    let file = directory.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected an I/O slot file",
        ));
    }
    Ok(file.into_std())
}

pub(super) fn try_lock(file: &File, shared: bool) -> io::Result<bool> {
    match if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    } {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub(super) struct Lock<'a>(&'a File);

/// The observer opens a separate description. Taking its exclusive lock proves that the publisher has released its lease.
pub(super) fn unowned(file: &File) -> io::Result<bool> {
    if try_lock(file, false)? {
        file.unlock()?;
        return Ok(true);
    }
    Ok(false)
}

impl<'a> Lock<'a> {
    pub(super) fn exclusive(file: &'a File) -> io::Result<Self> {
        file.lock()?;
        Ok(Self(file))
    }

    pub(super) fn read(
        file: &'a File,
        control: &ProductionControl<'_>,
    ) -> Result<Self, FileObservationError> {
        loop {
            control.check()?;
            if try_lock(file, true)? {
                return Ok(Self(file));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
