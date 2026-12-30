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
use uqa_core::{
    agtype,
    memory::{Produced, ProductionControl, ProductionString, ProductionVec},
    Value,
};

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
    binding: Option<&crate::ast::FunctionBinding>,
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    control.check()?;
    match (operation, arguments) {
        (AGEFunction::Index(proc), values) => {
            Ok(control.finish(proc.evaluate(values, control)?, control.empty_reservation())?)
        }
        (AGEFunction::Operator(row), values) => {
            Ok(control.retain_external_value(row.apply(values, engine, control)?)?)
        }
        (AGEFunction::Cast(cast), [value]) => cast.apply(value, engine, control),
        (AGEFunction::GraphID, [Value::Int(label), Value::Int(entry)]) => Ok(control.finish(
            Value::Int(compose_graphid(*label, *entry)?),
            control.empty_reservation(),
        )?),
        (AGEFunction::GraphID, [Value::Null, _] | [_, Value::Null]) => Err(error(
            "22004",
            "label_id and entry_id must not be null".into(),
        )),
        (AGEFunction::EmptyMap | AGEFunction::Map, values) => {
            let catalog = engine.map(crate::expr::EngineValueCatalog);
            let catalog = catalog
                .as_ref()
                .map(|catalog| catalog as &dyn crate::expr::SQLValueCatalog);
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
            let is_agtype = |i| {
                binding
                    .and_then(|binding| binding.expanded_output_type(i))
                    .and_then(AGEBaseType::from_oid)
                    == Some(AGEBaseType::Value)
            };
            let mut keys = ProductionVec::new(*control);
            keys.reserve(pairs.len())?;
            for (position, [key, _]) in pairs.iter().enumerate() {
                if matches!(key, Value::Null) {
                    return Err(error(
                        "22023",
                        format!("argument {}: key must not be null", position * 2 + 1),
                    ));
                }
                let text = if is_agtype(position * 2) {
                    agtype_key(key, control)?
                } else {
                    crate::expr::validate_json_object_key_type_with_catalog(key, catalog)?;
                    crate::expr::json::scalar_key_with_control(key, catalog, control)?
                };
                keys.push_produced(text)?;
            }
            let mut output = ProductionString::new(*control);
            agtype::render_object_into(
                keys.iter().enumerate().map(|(i, key)| (key.as_str(), i)),
                &mut output,
                |i, out| -> Result<(), SQLError> {
                    let value = &pairs[i][1];
                    match value {
                        Value::Str(text) | Value::JsonB(text) if is_agtype(i * 2 + 1) => {
                            out.push_str(text)?;
                        }
                        Value::Json(text) | Value::JsonB(text) => {
                            crate::expr::json::append_agtype_json(
                                text,
                                matches!(value, Value::JsonB(_)),
                                out,
                                control,
                            )?;
                        }
                        Value::Temporal(value) => {
                            let text = crate::expr::conversion::temporal_json(value, control)?;
                            out.push_str(&crate::expr::quote_json_string_with_control(
                                &text, control,
                            )?)?;
                        }
                        _ if crate::expr::enums::needs_catalog_output(value) => {
                            let rendered = crate::expr::enums::render_enum_labels_with_control(
                                catalog, value, control,
                            )?;
                            agtype::render_into(&rendered, out)?;
                        }
                        _ => agtype::render_into(value, out)?,
                    }
                    Ok(())
                },
            )?;
            let (text, lease) = output.finish()?.into_parts();
            Ok(control.finish(Value::Str(text), lease)?)
        }
        _ => Err(SQLError::Internal(
            "invalid arguments for bound AGE function".into(),
        )),
    }
}

fn agtype_key(key: &Value, control: &ProductionControl<'_>) -> Result<Produced<String>, SQLError> {
    let invalid = || {
        error(
            "22023",
            "agtype_build_map_as_agtype_value only supports scalar arguments".into(),
        )
    };
    let decoded;
    let key = if let Some(text) = agtype::rendered(key) {
        decoded = AGEFunction::decode(text, control)?;
        &*decoded
    } else {
        key
    };
    crate::expr::validate_json_object_key_type(key).map_err(|_| invalid())?;
    crate::expr::value_to_string_with_control(key, control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn map_keys_follow_the_scalar_sql_contract_and_last_key_wins() {
        let control = ProductionControl::uncontrolled();
        for key in [
            Value::Json("1".into()),
            Value::JsonB("{}".into()),
            Value::List(Vec::new()),
            Value::Map(std::collections::BTreeMap::new()),
        ] {
            let err =
                execute(AGEFunction::Map, &[key, Value::Null], None, None, &control).unwrap_err();
            assert_eq!(err.sqlstate(), Some("22023"));
            assert!(err.to_string().contains("key value must be scalar"));
        }
        let bytes = Value::Bytes(vec![0x41, 0xff]);
        let key = Value::Str("k".into());
        let fields = [
            key.clone(),
            Value::Int(0),
            bytes.clone(),
            Value::Int(1),
            key,
            bytes,
        ];
        let text = execute(AGEFunction::Map, &fields, None, None, &control).unwrap();
        assert_eq!(
            *text,
            Value::Str(r#"{"k": "\\x41ff", "\\x41ff": 1}"#.into())
        );
    }

    #[test]
    fn nested_json_numbers_keep_their_source_type_in_age_maps() {
        let control = ProductionControl::uncontrolled();
        let json = r#"{"b":1.500,"a":[1,2],"c":3,"c":4}"#;
        let output = execute(
            AGEFunction::Map,
            &[
                Value::Str("t".into()),
                Value::Json(json.into()),
                Value::Str("b".into()),
                Value::JsonB(json.into()),
            ],
            None,
            None,
            &control,
        )
        .unwrap();
        assert_eq!(*output,Value::Str(r#"{"b": {"a": [1::numeric, 2::numeric], "b": 1.500::numeric, "c": 4::numeric}, "t": {"a": [1, 2], "b": 1.5, "c": 4}}"#.into()));
    }

    #[test]
    fn map_escapes_are_admitted_before_construction_and_release_on_error() {
        let token = CancellationToken::new();
        let budget = MemoryBudget::new(8192);
        let control = ProductionControl::new(&budget, &token, &token);
        let map = |text: String| {
            execute(
                AGEFunction::Map,
                &[Value::Str("key".into()), Value::Str(text)],
                None,
                None,
                &control,
            )
        };
        let result = map("x".repeat(512)).unwrap();
        assert!(result.is_retained_by(&budget));
        drop(result);
        assert_eq!(budget.used(), 0);
        let err = map("\u{01}".repeat(2048)).unwrap_err();
        assert_eq!(err.sqlstate(), Some("53200"));
        assert_eq!(budget.used(), 0);
        token.cancel();
        assert_eq!(map("x".into()).unwrap_err().sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn nested_nonfinite_numbers_are_rejected_by_json_input() {
        for target in ["json", "jsonb"] {
            let conversion =
                crate::semantics::age_cypher::ColumnCoercion::bind(target, "payload", None)
                    .unwrap();
            for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                let value = Value::List(vec![Value::Float(number)]);
                let result = conversion.apply(value);
                assert_eq!(result.unwrap_err().sqlstate(), Some("22P02"));
            }
        }
    }
}
