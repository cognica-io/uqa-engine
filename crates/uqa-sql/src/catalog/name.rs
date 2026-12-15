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
