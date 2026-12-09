//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `SQLite` supplies the owning database name when its VFS opens a database, rollback journal or WAL.

use rusqlite::ffi;
use std::{
    ffi::{c_int, CStr},
    path::Path,
};
use uqa_storage::file_io::DatabaseFileIO;

pub(super) struct DatabaseFilename<'a> {
    pub(super) database: &'a Path,
    file: &'a Path,
}

impl<'a> DatabaseFilename<'a> {
    /// # Safety
    /// The filename and flags must be the original pair passed to `xOpen` by `SQLite`. The borrow ends before `SQLite` closes the file.
    #[allow(unsafe_code)]
    pub(super) unsafe fn from_open(name: &'a CStr, flags: c_int) -> Option<Self> {
        if flags & ffi::SQLITE_OPEN_MEMORY != 0 {
            return None;
        }
        let file = path(name)?;
        let database = if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 {
            file
        } else if flags & (ffi::SQLITE_OPEN_WAL | ffi::SQLITE_OPEN_MAIN_JOURNAL) != 0 {
            // SAFETY: SQLite documents this translation for the main journal and WAL xOpen filenames. Unnamed or unrelated temporary files never enter this call.
            let owner = unsafe { ffi::sqlite3_filename_database(name.as_ptr()) };
            if owner.is_null() {
                return None;
            }
            path(unsafe { CStr::from_ptr(owner) })?
        } else {
            return None;
        };
        Some(Self { database, file })
    }

    pub(super) fn requests(&self) -> Option<DatabaseFileIO> {
        let db = DatabaseFileIO::open(self.database).ok()?;
        if self.database == self.file {
            Some(db)
        } else {
            db.related_file(self.file).ok()
        }
    }
}

#[cfg(unix)]
fn path(name: &CStr) -> Option<&Path> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    (!name.to_bytes().is_empty()).then(|| Path::new(OsStr::from_bytes(name.to_bytes())))
}

#[cfg(not(unix))]
fn path(name: &CStr) -> Option<&Path> {
    name.to_str()
        .ok()
        .filter(|name| !name.is_empty())
        .map(Path::new)
}

#[cfg(test)]
mod tests;
