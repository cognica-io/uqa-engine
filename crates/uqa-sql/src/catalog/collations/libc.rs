//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Use the operating system's locale catalog without changing the process locale.

use crate::{catalog::conversions, SQLError};
use std::cmp::Ordering;
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr};
use std::ptr::NonNull;
use uqa_core::memory::{Produced, ProductionControl, ProductionString};
use uqa_pg_regex::{CtypeOperation, NativeCtype};

extern "C" {
    fn uqa_sql_libc_codeset(name: *const c_char, output: *mut c_char, capacity: usize);
    fn uqa_sql_libc_open(
        collate: *const c_char,
        ctype: *const c_char,
        category: *mut c_int,
        error_number: *mut c_int,
        message: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
    fn uqa_sql_libc_close(locale: *mut c_void);
    fn uqa_sql_libc_case(locale: *mut c_void, character: u32, upper: c_int) -> u32;
    fn uqa_sql_libc_classify(locale: *mut c_void, character: u32, property: u32) -> c_int;
    #[cfg(not(windows))]
    fn uqa_sql_libc_compare(
        locale: *mut c_void,
        left: *const c_char,
        right: *const c_char,
    ) -> c_int;
    #[cfg(windows)]
    fn uqa_sql_libc_compare(locale: *mut c_void, left: *const u16, right: *const u16) -> c_int;
    fn uqa_sql_libc_version(name: *const c_char, output: *mut c_char, capacity: usize) -> c_ulong;
}

fn terminated(name: &str, control: &ProductionControl<'_>) -> Result<Produced<String>, SQLError> {
    let mut value = ProductionString::new(*control);
    for bytes in name.as_bytes().chunks(4096) {
        control.check()?;
        if bytes.contains(&0) {
            return Err(SQLError::Routine {
                sqlstate: "22021".into(),
                message: "invalid byte sequence for encoding \"UTF8\": 0x00".into(),
            });
        }
    }
    value.push_str(name)?;
    value.push('\0')?;
    Ok(value.finish()?)
}

fn output(buffer: &[u8]) -> &str {
    CStr::from_bytes_until_nul(buffer)
        .ok()
        .and_then(|s| s.to_str().ok())
        .unwrap_or("")
}

pub(super) fn check_encoding(
    collate: &str,
    ctype: &str,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    for (category, name) in [("LC_CTYPE", ctype), ("LC_COLLATE", collate)] {
        let input = terminated(name, control)?;
        let mut buffer = [0_u8; 128];
        // SAFETY: input is NUL-terminated and the native function bounds every write to the buffer.
        unsafe {
            uqa_sql_libc_codeset(
                input.as_ptr().cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            );
        }
        let id = conversions::encoding_id(output(&buffer));
        if !matches!(id, -1 | 0 | 6) {
            return Err(SQLError::Diagnostic {
                sqlstate: "22023".into(),
                message: format!("encoding \"UTF8\" does not match locale \"{name}\""),
                detail: Some(format!(
                    "The chosen {category} setting requires encoding \"{}\".",
                    conversions::encoding_name(id)
                )),
                hint: None,
            });
        }
    }
    Ok(())
}

pub(crate) struct LibcLocale(NonNull<c_void>);

// SAFETY: the owned locale is immutable after creation and the explicit-locale APIs accept its handle on any thread. Only its owner frees it.
unsafe impl Send for LibcLocale {}

impl NativeCtype for LibcLocale {
    fn apply(&self, operation: CtypeOperation, code: u32) -> u32 {
        use CtypeOperation::{ToLower, ToUpper};
        // SAFETY: the handle stays live for this call. The platform adapter checks the width of its wide-character type.
        unsafe {
            match operation {
                ToLower | ToUpper => {
                    uqa_sql_libc_case(self.0.as_ptr(), code, c_int::from(operation == ToUpper))
                }
                property => {
                    u32::from(uqa_sql_libc_classify(self.0.as_ptr(), code, property as u32) != 0)
                }
            }
        }
    }
}

impl LibcLocale {
    pub(crate) fn open(
        collate: &str,
        ctype: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let coll = terminated(collate, control)?;
        let typ = terminated(ctype, control)?;
        let mut number = 0;
        let mut category = 0;
        let mut buffer = [0_u8; 256];
        // SAFETY: each name is NUL-terminated, the outputs are writable and a successful call transfers one owned locale.
        let handle = unsafe {
            uqa_sql_libc_open(
                coll.as_ptr().cast(),
                typ.as_ptr().cast(),
                &raw mut category,
                &raw mut number,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if let Some(handle) = NonNull::new(handle) {
            return Ok(Self(handle));
        }
        if category < 0 {
            return Err(SQLError::Routine { sqlstate: "0A000".into(), message: "collations with different collate and ctype values are not supported on this platform".into() });
        }
        let name = if category == 1 { collate } else { ctype };
        let detail = (std::io::Error::from_raw_os_error(number).kind() == std::io::ErrorKind::NotFound).then(||
        format!("The operating system could not find any locale data for the locale name \"{name}\"."));
        Err(SQLError::Diagnostic {
            sqlstate: "22023".into(),
            message: format!("could not create locale \"{name}\": {}", output(&buffer)),
            detail,
            hint: None,
        })
    }

    pub(crate) fn map_case(&self, character: char, upper: bool) -> char {
        let operation = if upper {
            CtypeOperation::ToUpper
        } else {
            CtypeOperation::ToLower
        };
        char::from_u32(self.apply(operation, u32::from(character))).unwrap_or(character)
    }

    pub(crate) fn is_alphanumeric(&self, character: char) -> bool {
        self.apply(CtypeOperation::Alnum, u32::from(character)) != 0
    }

    pub(super) fn compare(
        &self,
        left: &str,
        right: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Ordering, SQLError> {
        #[cfg(not(windows))]
        let (left, right) = (terminated(left, control)?, terminated(right, control)?);
        #[cfg(windows)]
        let (left, right) = (wide_text(left, control)?, wide_text(right, control)?);
        // SAFETY: the locale is live and both buffers hold NUL-terminated strings in the platform encoding.
        let order = unsafe {
            uqa_sql_libc_compare(self.0.as_ptr(), left.as_ptr().cast(), right.as_ptr().cast())
        };
        control.check()?;
        Ok(order.cmp(&0))
    }
}

impl Drop for LibcLocale {
    fn drop(&mut self) {
        // SAFETY: open transfers this handle and the owner releases it exactly once.
        unsafe { uqa_sql_libc_close(self.0.as_ptr()) };
    }
}

#[cfg(windows)]
fn wide_text(text: &str, control: &ProductionControl<'_>) -> Result<Produced<Vec<u16>>, SQLError> {
    let mut value = uqa_core::memory::ProductionVec::new(*control);
    for unit in text.encode_utf16() {
        if unit == 0 {
            return Err(SQLError::Routine {
                sqlstate: "22021".into(),
                message: "invalid byte sequence for encoding \"UTF8\": 0x00".into(),
            });
        }
        value.push_copy(unit)?;
    }
    value.push_copy(0)?;
    Ok(value.finish()?)
}

pub(super) fn version(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<String>, SQLError> {
    if name.eq_ignore_ascii_case("C")
        || name.eq_ignore_ascii_case("POSIX")
        || name.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("C."))
    {
        return Ok(None);
    }
    let locale = terminated(name, control)?;
    let mut buffer = [0_u8; 128];
    // SAFETY: locale is NUL-terminated, and the output capacity matches the provided allocation.
    let status = unsafe {
        uqa_sql_libc_version(
            locale.as_ptr().cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if status != 0 {
        let message = if cfg!(windows) {
            format!("could not get collation version for locale \"{name}\": error code {status}")
        } else {
            format!("could not load locale \"{name}\"")
        };
        return Err(SQLError::Routine {
            sqlstate: "XX000".into(),
            message,
        });
    }
    let text = output(&buffer);
    Ok((!text.is_empty()).then(|| text.to_owned()))
}
