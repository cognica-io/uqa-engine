//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Storage width of the `PostgreSQL` SQL type `name` and generated identifiers.

pub(crate) use uqa_core::catalog_identity::NAME_STORAGE_BYTES as STORAGE_BYTES;
pub(crate) const MAX_BYTES: usize = STORAGE_BYTES - 1;

/// `PostgreSQL` reserves this prefix for system roles and schemas after identifier parsing.
pub(crate) const RESERVED_PREFIX: &str = "pg_";

pub(crate) fn is_reserved(name: &str) -> bool {
    name.starts_with(RESERVED_PREFIX)
}

pub(crate) fn valid_stored_identifier(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_BYTES && !name.contains('\0')
}

/// Keep complete UTF-8 characters in the available bytes of a `name` value.
pub(crate) fn prefix(value: &str, reserved: usize) -> &str {
    let mut end = value.len().min(MAX_BYTES.saturating_sub(reserved));
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// Fixed-width catalog identifier, including the final zero and deterministic padding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct StoredName([u8; STORAGE_BYTES]);

impl StoredName {
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        if !valid_stored_identifier(name) {
            return None;
        }
        let mut bytes = [0; STORAGE_BYTES];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Some(Self(bytes))
    }

    pub(crate) fn from_bytes(bytes: [u8; STORAGE_BYTES]) -> Option<Self> {
        let end = bytes.iter().position(|&byte| byte == 0)?;
        if end == 0 || bytes[end..].iter().any(|&byte| byte != 0) {
            return None;
        }
        std::str::from_utf8(&bytes[..end]).ok()?;
        Some(Self(bytes))
    }

    pub(crate) fn bytes(&self) -> &[u8; STORAGE_BYTES] {
        &self.0
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        let end = self
            .0
            .iter()
            .position(|&byte| byte == 0)
            .expect("terminated name");
        std::str::from_utf8(&self.0[..end]).expect("validated catalog identifier")
    }
}
