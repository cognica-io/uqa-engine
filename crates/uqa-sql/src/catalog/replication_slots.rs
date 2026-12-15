//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Names shared by slots and subscription configuration.

use crate::SQLError;

pub fn validate_name(name: &str) -> Result<(), SQLError> {
    let (sqlstate, reason, hint) = if name.is_empty() {
        ("42602", "is too short", None)
    } else if name.len() > super::name::MAX_BYTES {
        ("42622", "is too long", None)
    } else if !name
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        (
            "42602",
            "contains invalid character",
            Some("Replication slot names may only contain lower case letters, numbers, and the underscore character.".into()),
        )
    } else {
        return Ok(());
    };
    Err(SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message: format!("replication slot name \"{name}\" {reason}"),
        detail: None,
        hint,
    })
}
