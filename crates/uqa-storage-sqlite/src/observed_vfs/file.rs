//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep the platform's file object, method version, optional methods and close contract intact.

use super::{parent, VFS};
use rusqlite::ffi;
use std::{
    ffi::{c_int, c_void, CStr},
    path::Path,
    ptr,
};
use uqa_storage::file_io::{DatabaseFileIO, FileOperation};

type File = ffi::sqlite3_file;
type Methods = ffi::sqlite3_io_methods;

#[repr(C)]
pub(super) struct ObservedFile {
    base: File,
    owner: *mut Owner,
}

struct Owner {
    native: *mut File,
    methods: Methods,
    io: DatabaseFileIO,
}

pub(super) unsafe extern "C" fn open(
    vfs: *mut VFS,
    name: ffi::sqlite3_filename,
    file: *mut File,
    flags: c_int,
    actual_flags: *mut c_int,
) -> c_int {
    let native_vfs = unsafe { parent(vfs) };
    let open = unsafe { (*native_vfs).xOpen.expect("registered VFS xOpen") };
    if name.is_null()
        || flags & ffi::SQLITE_OPEN_MAIN_DB == 0
        || flags & ffi::SQLITE_OPEN_MEMORY != 0
    {
        // The outer allocation is at least as large as the parent's native file.
        return unsafe { open(native_vfs, name, file, flags, actual_flags) };
    }
    let file_name = unsafe { CStr::from_ptr(name) };
    #[cfg(unix)]
    let path = Path::new(
        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(file_name.to_bytes()),
    );
    #[cfg(not(unix))]
    let path_text = file_name.to_string_lossy();
    #[cfg(not(unix))]
    let path = Path::new(path_text.as_ref());
    let Ok(io) = DatabaseFileIO::open(path) else {
        // Preserve the native open result if this VFS name cannot identify a database in the filesystem.
        return unsafe { open(native_vfs, name, file, flags, actual_flags) };
    };
    unsafe { (*file).pMethods = ptr::null() };
    let size = unsafe { (*native_vfs).szOsFile };
    let Ok(size) = usize::try_from(size) else {
        return ffi::SQLITE_CANTOPEN;
    };
    if size < size_of::<File>() {
        return ffi::SQLITE_CANTOPEN;
    }
    // SQLite allocates and aligns native VFS objects. xOpen expects zeroed storage and may install xClose even when it fails.
    let native = unsafe { ffi::sqlite3_malloc64(size as u64).cast::<File>() };
    if native.is_null() {
        return ffi::SQLITE_NOMEM;
    }
    unsafe { ptr::write_bytes(native.cast::<u8>(), 0, size) };
    let rc = unsafe { open(native_vfs, name, native, flags, actual_flags) };
    if rc != ffi::SQLITE_OK {
        unsafe {
            if let Some(close) = (*native)
                .pMethods
                .as_ref()
                .and_then(|methods| methods.xClose)
            {
                close(native);
            }
            ffi::sqlite3_free(native.cast());
        }
        return rc;
    }
    let method_table = unsafe { (*native).pMethods };
    let owner = Box::new(Owner {
        native,
        methods: unsafe { forwarded(method_table) },
        io,
    });
    let methods = &raw const owner.methods;
    unsafe {
        file.cast::<ObservedFile>().write(ObservedFile {
            base: File { pMethods: methods },
            owner: Box::into_raw(owner),
        });
    }
    ffi::SQLITE_OK
}

unsafe fn forwarded(base: *const Methods) -> Methods {
    let version = unsafe { (*base).iVersion };
    // Never read an optional field beyond the table version published by xOpen.
    macro_rules! method {
        ($since:literal, $field:ident, $forward:ident) => {
            if version >= $since {
                unsafe { (*base).$field }.map(|_| $forward as _)
            } else {
                None
            }
        };
    }
    Methods {
        iVersion: version.min(3),
        xClose: Some(close),
        xRead: method!(1, xRead, read),
        xWrite: method!(1, xWrite, write),
        xTruncate: method!(1, xTruncate, truncate),
        xSync: method!(1, xSync, sync),
        xFileSize: method!(1, xFileSize, size),
        xLock: method!(1, xLock, lock),
        xUnlock: method!(1, xUnlock, unlock),
        xCheckReservedLock: method!(1, xCheckReservedLock, reserved),
        xFileControl: method!(1, xFileControl, control),
        xSectorSize: method!(1, xSectorSize, sector),
        xDeviceCharacteristics: method!(1, xDeviceCharacteristics, characteristics),
        xShmMap: method!(2, xShmMap, shm_map),
        xShmLock: method!(2, xShmLock, shm_lock),
        xShmBarrier: method!(2, xShmBarrier, shm_barrier),
        xShmUnmap: method!(2, xShmUnmap, shm_unmap),
        xFetch: method!(3, xFetch, fetch),
        xUnfetch: method!(3, xUnfetch, unfetch),
    }
}

unsafe extern "C" fn close(file: *mut File) -> c_int {
    // SQLite closes exactly once and has released every user of this file and its methods.
    let owner = unsafe { Box::from_raw((*file.cast::<ObservedFile>()).owner) };
    let native = owner.native;
    let rc = unsafe { (*(*native).pMethods).xClose.expect("native xClose")(native) };
    unsafe {
        (*file).pMethods = ptr::null();
        ffi::sqlite3_free(native.cast());
    }
    rc
}

unsafe fn transfer(
    file: *mut File,
    operation: FileOperation,
    offset: i64,
    amount: c_int,
    perform: impl FnOnce(*mut File) -> c_int,
) -> c_int {
    let owner = unsafe { &*(*file.cast::<ObservedFile>()).owner };
    let native = owner.native;
    let (Ok(offset), Ok(length)) = (u64::try_from(offset), usize::try_from(amount)) else {
        return perform(native);
    };
    // xRead zero-fills on SQLITE_IOERR_SHORT_READ. Its return code does not expose the count read. An SQLITE_OK read or write transfers the entire requested range.
    owner.io.observe(
        operation,
        offset,
        length,
        || perform(native),
        |code| (*code == ffi::SQLITE_OK).then_some(amount),
    )
}

unsafe extern "C" fn read(file: *mut File, out: *mut c_void, amount: c_int, offset: i64) -> c_int {
    unsafe {
        transfer(file, FileOperation::Read, offset, amount, |native| {
            (*(*native).pMethods)
                .xRead
                .expect("registered native xRead")(native, out, amount, offset)
        })
    }
}

unsafe extern "C" fn write(
    file: *mut File,
    data: *const c_void,
    amount: c_int,
    offset: i64,
) -> c_int {
    unsafe {
        transfer(file, FileOperation::Write, offset, amount, |native| {
            (*(*native).pMethods)
                .xWrite
                .expect("registered native xWrite")(native, data, amount, offset)
        })
    }
}

macro_rules! delegate {
    ($name:ident, $field:ident, ($($arg:ident: $ty:ty),*) -> $return:ty) => {
        unsafe extern "C" fn $name(file: *mut File, $($arg: $ty),*) -> $return {
            let native = unsafe { (*(*file.cast::<ObservedFile>()).owner).native };
            unsafe { (*(*native).pMethods).$field.expect("registered native file method")(native, $($arg),*) }
        }
    };
}

delegate!(truncate, xTruncate, (length: i64) -> c_int);
delegate!(sync, xSync, (flags: c_int) -> c_int);
delegate!(size, xFileSize, (length: *mut i64) -> c_int);
delegate!(lock, xLock, (mode: c_int) -> c_int);
delegate!(unlock, xUnlock, (mode: c_int) -> c_int);
delegate!(reserved, xCheckReservedLock, (out: *mut c_int) -> c_int);
delegate!(control, xFileControl, (op: c_int, argument: *mut c_void) -> c_int);
delegate!(sector, xSectorSize, () -> c_int);
delegate!(characteristics, xDeviceCharacteristics, () -> c_int);
delegate!(shm_map, xShmMap, (page: c_int, size: c_int, extend: c_int, out: *mut *mut c_void) -> c_int);
delegate!(shm_lock, xShmLock, (offset: c_int, amount: c_int, flags: c_int) -> c_int);
delegate!(shm_barrier, xShmBarrier, () -> ());
delegate!(shm_unmap, xShmUnmap, (delete: c_int) -> c_int);
delegate!(fetch, xFetch, (offset: i64, amount: c_int, out: *mut *mut c_void) -> c_int);
delegate!(unfetch, xUnfetch, (offset: i64, pointer: *mut c_void) -> c_int);
