//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe database-file transfers through a forwarding `SQLite` VFS. The selected platform VFS owns the file and receives its own VFS pointer for every call.
#![allow(unsafe_code)] // The public SQLite VFS ABI uses pointers and C callbacks.

use rusqlite::{ffi, Connection, OpenFlags};
use std::{
    collections::HashMap,
    ffi::{c_char, c_int, c_void, CStr, CString},
    path::Path,
    ptr,
    sync::LazyLock,
};

mod file;

type VFS = ffi::sqlite3_vfs;
type Symbol = Option<unsafe extern "C" fn(*mut VFS, *mut c_void, *const c_char)>;

static REGISTERED: LazyLock<parking_lot::Mutex<HashMap<usize, &'static str>>> =
    LazyLock::new(Default::default);

pub(super) fn open(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let vfs =
        registered().map_err(|code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))?;
    Connection::open_with_flags_and_vfs(path, flags, vfs)
}

fn registered() -> Result<&'static str, c_int> {
    let mut registered = REGISTERED.lock();
    // SAFETY: SQLite owns the registered VFS. A native VFS selected by an open database has to remain valid until that database closes.
    let native = unsafe { ffi::sqlite3_vfs_find(ptr::null()) };
    if native.is_null() {
        return Err(ffi::SQLITE_NOTFOUND);
    }
    let version = unsafe { (*native).iVersion };
    // Older VFS registrations may end at the last field of their advertised version.
    macro_rules! method {
        ($since:literal, $field:ident, $forward:ident) => {
            if version >= $since {
                unsafe { (*native).$field }.map(|_| $forward as _)
            } else {
                None
            }
        };
    }
    if let Some(name) = registered.get(&(native as usize)) {
        return Ok(name);
    }
    let name = CString::new(format!("uqa_file_io_{}", registered.len()))
        .expect("numeric VFS identity")
        .into_raw();
    let vfs = Box::new(VFS {
        iVersion: version.min(3),
        szOsFile: unsafe { (*native).szOsFile }.max(size_of::<file::ObservedFile>() as c_int),
        mxPathname: unsafe { (*native).mxPathname },
        pNext: ptr::null_mut(),
        zName: name,
        pAppData: native.cast(),
        xOpen: Some(file::open),
        xDelete: method!(1, xDelete, delete),
        xAccess: method!(1, xAccess, access),
        xFullPathname: method!(1, xFullPathname, full_path),
        xDlOpen: method!(1, xDlOpen, dl_open),
        xDlError: method!(1, xDlError, dl_error),
        xDlSym: method!(1, xDlSym, dl_symbol),
        xDlClose: method!(1, xDlClose, dl_close),
        xRandomness: method!(1, xRandomness, randomness),
        xSleep: method!(1, xSleep, sleep),
        xCurrentTime: method!(1, xCurrentTime, current_time),
        xGetLastError: method!(1, xGetLastError, last_error),
        xCurrentTimeInt64: method!(2, xCurrentTimeInt64, time_int64),
        xSetSystemCall: method!(3, xSetSystemCall, set_call),
        xGetSystemCall: method!(3, xGetSystemCall, get_call),
        xNextSystemCall: method!(3, xNextSystemCall, next_call),
    });
    // SAFETY: the name and the registered parent stay at their original addresses for every open connection.
    if let Err(rc) = unsafe { crate::vfs_registration::register(vfs) } {
        // SAFETY: SQLite did not retain the name after a failed registration.
        drop(unsafe { CString::from_raw(name) });
        return Err(rc);
    }
    // SAFETY: a registered VFS retains its immutable name for the lifetime of the process.
    let name = unsafe { CStr::from_ptr(name) };
    let name = name.to_str().expect("numeric VFS identity");
    registered.insert(native as usize, name);
    Ok(name)
}

unsafe fn parent(vfs: *mut VFS) -> *mut VFS {
    unsafe { (*vfs).pAppData.cast() }
}

// SQLite calls a forwarding method only when its parent supplied that method.
macro_rules! delegate {
    ($name:ident, $field:ident, ($($arg:ident: $ty:ty),*) -> $return:ty) => {
        unsafe extern "C" fn $name(vfs: *mut VFS, $($arg: $ty),*) -> $return {
            let native = unsafe { parent(vfs) };
            unsafe { (*native).$field.expect("registered native VFS method")(native, $($arg),*) }
        }
    };
}

delegate!(delete, xDelete, (name: *const c_char, sync: c_int) -> c_int);
delegate!(access, xAccess, (name: *const c_char, flags: c_int, result: *mut c_int) -> c_int);
delegate!(full_path, xFullPathname, (name: *const c_char, size: c_int, out: *mut c_char) -> c_int);
delegate!(dl_open, xDlOpen, (name: *const c_char) -> *mut c_void);
delegate!(dl_error, xDlError, (size: c_int, out: *mut c_char) -> ());
delegate!(dl_symbol, xDlSym, (handle: *mut c_void, symbol: *const c_char) -> Symbol);
delegate!(dl_close, xDlClose, (handle: *mut c_void) -> ());
delegate!(randomness, xRandomness, (size: c_int, out: *mut c_char) -> c_int);
delegate!(sleep, xSleep, (micros: c_int) -> c_int);
delegate!(current_time, xCurrentTime, (out: *mut f64) -> c_int);
delegate!(last_error, xGetLastError, (size: c_int, out: *mut c_char) -> c_int);
delegate!(time_int64, xCurrentTimeInt64, (out: *mut i64) -> c_int);
delegate!(set_call, xSetSystemCall, (name: *const c_char, call: ffi::sqlite3_syscall_ptr) -> c_int);
delegate!(get_call, xGetSystemCall, (name: *const c_char) -> ffi::sqlite3_syscall_ptr);
delegate!(next_call, xNextSystemCall, (name: *const c_char) -> *const c_char);
