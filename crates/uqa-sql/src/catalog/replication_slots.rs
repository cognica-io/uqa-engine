//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Names shared by slots and subscription configuration.

pub mod reports;

use crate::SQLError;
use uqa_core::replication_slot::{SlotName, SlotNameError};

pub fn validate_name(name: &str) -> Result<(), SQLError> {
    slot_name(name).map(drop)
}

pub fn slot_name(name: &str) -> Result<SlotName, SQLError> {
    let (sqlstate, reason, hint) = match SlotName::parse(name) {
        Ok(value) => return Ok(value),
        Err(SlotNameError::Empty) => ("42602", "is too short", None),
        Err(SlotNameError::TooLong) => ("42622", "is too long", None),
        Err(SlotNameError::Character) => (
            "42602",
            "contains invalid character",
            Some("Replication slot names may only contain lower case letters, numbers, and the underscore character.".into()),
        ),
    };
    Err(SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message: format!("replication slot name \"{name}\" {reason}"),
        detail: None,
        hint,
    })
}
