//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `SQLite` retains the address of a successfully registered VFS table.
#![allow(unsafe_code)] // Table ownership crosses the SQLite registration ABI.

use rusqlite::ffi;
use std::ffi::c_int;

/// Register a process-lifetime VFS. The name, callback code and application data must stay valid for the lifetime of the registration.
pub(super) unsafe fn register(table: Box<ffi::sqlite3_vfs>) -> Result<(), c_int> {
    let table = Box::into_raw(table);
    // SAFETY: the caller owns the registration data; SQLite retains this allocation on success.
    let rc = unsafe { ffi::sqlite3_vfs_register(table, 0) };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        // SAFETY: registration failed and the raw allocation still belongs to the caller.
        drop(unsafe { Box::from_raw(table) });
        Err(rc)
    }
}
