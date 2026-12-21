//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Pure functions for AGE label defaults and constant expressions.

use crate::{
    catalog::{builtin_routines::AGEFunction, AGEBaseType},
    SQLError,
};
use uqa_core::Value;

fn error(code: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message,
    }
}

/// SQL accepts entry zero even though a generated sequence begins at one.
/// Its label must belong to the AGE label range.
fn compose_graphid(label: i64, entry: i64) -> Result<i64, SQLError> {
    use uqa_core::agtype::graphid::{
        graphid_bits, LABEL_IDS, MAX_GRAPHID_LABEL_ID, MAX_GRAPHID_SEQUENCE,
        VERTEX_DEFAULT_LABEL_ID,
    };
    let label = u32::try_from(label)
        .ok()
        .filter(|label| LABEL_IDS.contains(label))
        .ok_or_else(|| {
            error(
                "22023",
                format!("label_id must be {VERTEX_DEFAULT_LABEL_ID} .. {MAX_GRAPHID_LABEL_ID}"),
            )
        })?;
    let entry = u64::try_from(entry)
        .ok()
        .filter(|entry| *entry <= MAX_GRAPHID_SEQUENCE)
        .ok_or_else(|| {
            error(
                "22023",
                format!("entry_id must be 0 .. {MAX_GRAPHID_SEQUENCE}"),
            )
        })?;
    Ok(graphid_bits(label, entry).cast_signed())
}

pub(super) fn execute(
    operation: AGEFunction,
    arguments: &[Value],
    types: Option<&[u32]>,
) -> Result<Value, SQLError> {
    match (operation, arguments) {
        (AGEFunction::GraphID, [Value::Int(label), Value::Int(entry)]) => {
            compose_graphid(*label, *entry).map(Value::Int)
        }
        (AGEFunction::GraphID, [Value::Null, _] | [_, Value::Null]) => Err(error(
            "22004",
            "label_id and entry_id must not be null".into(),
        )),
        (AGEFunction::EmptyMap | AGEFunction::Map, values) => {
            let (pairs, remaining) = values.as_chunks::<2>();
            if !remaining.is_empty() {
                return Err(SQLError::Diagnostic {
                    sqlstate: "22023".into(),
                    message: "argument list must have been even number of elements".into(),
                    detail: None,
                    hint: Some(format!(
                        "The arguments of {}() must consist of alternating keys and values.",
                        operation.name()
                    )),
                });
            }
            let mut map = std::collections::BTreeMap::new();
            for (position, [key, value]) in pairs.iter().enumerate() {
                if *key == Value::Null {
                    return Err(error(
                        "22023",
                        format!("argument {}: key must not be null", position * 2 + 1),
                    ));
                }
                let key = crate::expr::value_to_string(key)?;
                let ty = types
                    .and_then(|t| t.get(position * 2 + 1))
                    .copied()
                    .and_then(AGEBaseType::from_oid);
                map.insert(key, (ty, value));
            }
            Ok(Value::Str(uqa_core::agtype::render_object(
                &map,
                |(ty, value), out| {
                    if let (Some(AGEBaseType::Value), Value::Str(text)) = (ty, value) {
                        out.push_str(text);
                    } else {
                        uqa_core::agtype::render_into(value, out);
                    }
                },
            )))
        }
        _ => Err(SQLError::Internal(
            "invalid arguments for bound AGE function".into(),
        )),
    }
}
