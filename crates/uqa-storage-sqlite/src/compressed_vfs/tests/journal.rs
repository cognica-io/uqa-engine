//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Explicit `SQLite` synchronization and publication of later journal changes.

use super::*;

thread_local! {
    static FAIL_NEXT_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(in crate::compressed_vfs) fn before_sync() -> std::io::Result<()> {
    if FAIL_NEXT_SYNC.replace(false) {
        return Err(std::io::Error::other("injected journal sync failure"));
    }
    Ok(())
}

#[test]
fn journal_close_preserves_the_last_successful_sync_until_another_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("database-journal");
    let open = || {
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let mut file = CompressedSQLiteFile {
            base: ffi::sqlite3_file {
                pMethods: ptr::null(),
            },
            handle: ptr::null_mut(),
        };
        // SAFETY: xOpen receives the full wrapper and the name lives until xOpen returns.
        let result = unsafe {
            vfs_open(
                ptr::null_mut(),
                name.as_ptr(),
                &raw mut file.base,
                ffi::SQLITE_OPEN_READWRITE
                    | ffi::SQLITE_OPEN_CREATE
                    | ffi::SQLITE_OPEN_MAIN_JOURNAL,
                ptr::null_mut(),
            )
        };
        assert_eq!(result, ffi::SQLITE_OK);
        file
    };
    let sync = IO_METHODS.xSync.unwrap();
    let write = IO_METHODS.xWrite.unwrap();
    let close = IO_METHODS.xClose.unwrap();
    let truncate = IO_METHODS.xTruncate.unwrap();
    let bytes = [1_u8, 2];
    let data = bytes.as_ptr().cast();
    // SAFETY: each successful xOpen owns its handle until exactly one xClose. Both writes read at most two bytes from bytes.
    unsafe {
        let mut file = open();
        assert_eq!(write(&raw mut file.base, data, 2, 0), ffi::SQLITE_OK);
        assert_eq!(
            sync(&raw mut file.base, ffi::SQLITE_SYNC_FULL),
            ffi::SQLITE_OK
        );
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(close(&raw mut file.base), ffi::SQLITE_OK);
        assert!(FAIL_NEXT_SYNC.replace(false));

        let mut file = open();
        assert_eq!(
            sync(&raw mut file.base, ffi::SQLITE_SYNC_FULL),
            ffi::SQLITE_OK
        );
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(
            sync(&raw mut file.base, ffi::SQLITE_SYNC_FULL),
            ffi::SQLITE_IOERR_FSYNC
        );
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(close(&raw mut file.base), ffi::SQLITE_IOERR_CLOSE);

        for resize in [false, true] {
            let mut file = open();
            assert_eq!(
                sync(&raw mut file.base, ffi::SQLITE_SYNC_FULL),
                ffi::SQLITE_OK
            );
            let result = if resize {
                truncate(&raw mut file.base, 1)
            } else {
                write(&raw mut file.base, data, 1, 1)
            };
            assert_eq!(result, ffi::SQLITE_OK);
            FAIL_NEXT_SYNC.set(true);
            assert_eq!(close(&raw mut file.base), ffi::SQLITE_IOERR_CLOSE);
        }
    }
}
