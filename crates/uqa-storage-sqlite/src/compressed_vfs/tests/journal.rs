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
    let database = directory.path().join("database");
    let journal = directory.path().join("rollback");
    let open = || CallbackFile::journal(&database, &journal);
    let sync = IO_METHODS.xSync.unwrap();
    let write = IO_METHODS.xWrite.unwrap();
    let truncate = IO_METHODS.xTruncate.unwrap();
    let bytes = [1_u8, 2];
    let data = bytes.as_ptr().cast();
    // SAFETY: each callback file owns its VFS handle. Both writes read at most two bytes from bytes.
    unsafe {
        let mut file = open();
        assert_eq!(write(file.base(), data, 2, 0), ffi::SQLITE_OK);
        assert_eq!(sync(file.base(), ffi::SQLITE_SYNC_FULL), ffi::SQLITE_OK);
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(file.close(), ffi::SQLITE_OK);
        assert!(FAIL_NEXT_SYNC.replace(false));

        let mut file = open();
        assert_eq!(sync(file.base(), ffi::SQLITE_SYNC_FULL), ffi::SQLITE_OK);
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(
            sync(file.base(), ffi::SQLITE_SYNC_FULL),
            ffi::SQLITE_IOERR_FSYNC
        );
        FAIL_NEXT_SYNC.set(true);
        assert_eq!(file.close(), ffi::SQLITE_IOERR_CLOSE);

        for resize in [false, true] {
            let mut file = open();
            assert_eq!(sync(file.base(), ffi::SQLITE_SYNC_FULL), ffi::SQLITE_OK);
            let result = if resize {
                truncate(file.base(), 1)
            } else {
                write(file.base(), data, 1, 1)
            };
            assert_eq!(result, ffi::SQLITE_OK);
            FAIL_NEXT_SYNC.set(true);
            assert_eq!(file.close(), ffi::SQLITE_IOERR_CLOSE);
        }
    }
}
