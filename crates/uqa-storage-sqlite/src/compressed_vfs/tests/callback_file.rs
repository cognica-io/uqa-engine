//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep the `SQLite` filename allocation and VFS storage alive through `xClose`.

use super::*;
use std::ffi::CString;

pub(super) struct CallbackFile {
    file: Box<CompressedSQLiteFile>,
    name: ffi::sqlite3_filename,
}

impl CallbackFile {
    pub(super) fn open(database: &Path, flags: c_int) -> Self {
        Self::open_file(database, None, flags)
    }

    pub(super) fn journal(database: &Path, journal: &Path) -> Self {
        Self::open_file(
            database,
            Some(journal),
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_MAIN_JOURNAL,
        )
    }

    fn open_file(database: &Path, journal: Option<&Path>, flags: c_int) -> Self {
        let path = |path: &Path| CString::new(path.to_str().unwrap()).unwrap();
        let database = path(database);
        let journal = journal.map(path);
        let file = Box::new(CompressedSQLiteFile {
            base: ffi::sqlite3_file {
                pMethods: ptr::null(),
            },
            handle: ptr::null_mut(),
        });
        // SAFETY: SQLite copies all three non-null strings. There are no URI parameters.
        let name = unsafe {
            ffi::sqlite3_create_filename(
                database.as_ptr(),
                journal.as_deref().unwrap_or(c"").as_ptr(),
                c"".as_ptr(),
                0,
                ptr::null_mut(),
            )
        };
        assert!(!name.is_null());
        let mut owner = Self { file, name };
        // SAFETY: the main name owns the journal name. Both and the complete
        // VFS allocation live until the opened file closes, including on unwind.
        let result = unsafe {
            let opened = if journal.is_some() {
                ffi::sqlite3_filename_journal(name)
            } else {
                name
            };
            assert!(!opened.is_null());
            vfs_open(
                ptr::null_mut(),
                opened,
                owner.base(),
                flags,
                ptr::null_mut(),
            )
        };
        assert_eq!(result, ffi::SQLITE_OK);
        owner
    }

    pub(super) fn base(&mut self) -> *mut ffi::sqlite3_file {
        // The C layout starts with sqlite3_file. Pass the entire VFS allocation.
        ptr::from_mut(self.file.as_mut()).cast()
    }

    pub(super) fn close(mut self) -> c_int {
        // SAFETY: this consumes the only open handle. xClose clears it on every outcome.
        unsafe { IO_METHODS.xClose.unwrap()(self.base()) }
    }
}

impl Drop for CallbackFile {
    fn drop(&mut self) {
        // SAFETY: close any still-open handle before freeing the original
        // sqlite3_create_filename allocation exactly once.
        unsafe {
            if !self.file.handle.is_null() {
                IO_METHODS.xClose.unwrap()(self.base());
            }
            ffi::sqlite3_free_filename(self.name);
        }
    }
}
