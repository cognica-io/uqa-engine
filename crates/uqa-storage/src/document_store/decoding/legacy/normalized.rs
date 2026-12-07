//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Historical JSON normalization recognizes serde's two private object envelopes before UQA value conversion.

use uqa_core::{
    json::{
        decode_json_string, observe_json_text_with_control, JsonInputError, JsonScalarProtocol,
        ScalarKind,
    },
    memory::Budgeted,
};

use super::{invalid_json, read_error, Member, StorageBackendResult, StorageReadControl};

pub(super) fn validate(input: &str, control: &StorageReadControl) -> StorageBackendResult<()> {
    observe_json_text_with_control(input.as_bytes(), &control.production_control(), None)
        .map(|_| ())
        .map_err(|error| match error {
            JsonInputError::Diagnostic(_) | JsonInputError::Invalid => {
                invalid_json("invalid persisted document JSON")
            }
            other => other.into(),
        })
}

pub(super) fn private_text(
    members: &[Member<'_>],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<(ScalarKind, Budgeted<String>)>> {
    let Some(member) = members.first() else {
        return Ok(None);
    };
    let Some(kind) = JsonScalarProtocol::installed().kind(&member.name) else {
        return Ok(None);
    };
    if members.len() != 1 {
        return Err(invalid_json(
            "legacy private JSON envelope has extra fields",
        ));
    }
    let text = decode_json_string(member.value, control.memory(), control.cancellation())
        .map_err(read_error)?;
    Ok(Some((kind, text)))
}
