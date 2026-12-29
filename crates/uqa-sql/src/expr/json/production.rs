//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admitted JSON input carriers and output share the scalar serializer and JSON token grammar.

use super::{Result, Value};
use crate::expr::composites::AnonymousFieldName;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString},
    ValueRetentionError,
};

mod access;
mod binary;
mod functions;
mod jsonpath;
pub(crate) use jsonpath::datum::{
    decode as decode_jsonpath_datum, encode as encode_jsonpath_datum,
};
pub use jsonpath::json_function_rows;
pub(in crate::expr) use jsonpath::{cast_path, positional as path_positional};
mod lexical_access;
mod members;
pub(in crate::expr) use members::inspect;
pub use members::json_member_rows;
mod mutation;
mod parsed;
mod records;
/// Project selected JSON sources against the call's declared record fields.
pub fn json_source_rows(
    function: crate::catalog::builtin_routines::JSONFunction,
    binding: Option<&crate::ast::FunctionBinding>,
    args: &[(Option<String>, Value)],
    columns: (&[String], &[String]),
    engine: &dyn crate::expr::EngineHook,
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Produced<Vec<Value>>> + Send + 'static> {
    let rows = if function.returns_record() {
        records::rows(function, binding, args, columns, engine, control)?
    } else {
        jsonpath::rows(function, binding, args, control)?
    };
    Ok(rows.into_owned_iter())
}
pub(super) use parsed::parse_json_value;
/// Resolve one signature before caller-specific argument handling can lose
/// parameter identities, names or the composite descriptor.
pub(in crate::expr) fn selected_scalar(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    args: &[(Option<String>, Value)],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    use crate::catalog::builtin_routines::{JSONFunction, JSONOperation};
    let function = JSONFunction::for_call(name, binding)?;
    match function.operation {
        JSONOperation::Path(op) => {
            Some(jsonpath::path_scalar(function, op, binding, args, control))
        }
        JSONOperation::Record(op) if !op.returns_set() => Some(records::record_scalar(
            function, binding, args, engine?, control,
        )),
        _ => None,
    }
}
mod pretty;
mod values;
mod writer;
pub(in crate::expr) use binary::{
    compare_jsonb_datums_with_control, hash_jsonb_with_control, JSONBInput,
};
pub(crate) use binary::{
    decode_jsonb_datum_with_control, encode_jsonb_datum, encode_jsonb_datum_with_control,
};
use values::Values;

/// Container capacities and their elements own separate leases. Dropping a replaced or temporary node releases all of its payloads without a process-wide cache.
enum Node {
    Null,
    Bool(bool),
    Number(Produced<String>),
    String(Produced<String>),
    Array(Values<Self>),
    Object(Values<Field>),
}

struct Field {
    key: Produced<String>,
    value: Node,
    ordinal: usize,
}

/// SQL JSON and JSONB use different number representations in AGE. Keep
/// the source type while writing every level of a parsed document.
pub(in crate::expr) fn append_agtype_json(
    text: &str,
    binary: bool,
    output: &mut ProductionString<'_>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    writer::write(
        &parsed::parse(text, control)?,
        writer::Style::AGType { binary },
        output,
        control,
    )
}

pub(in crate::expr) fn decoded_json_string(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let Node::String(value) = parsed::parse(text, control)? else {
        return Err(crate::SQLError::TypeMismatch(
            "expected a JSON string".into(),
        ));
    };
    Ok(value)
}

pub(crate) fn cast_json_value_with_control(
    value: &Value,
    jsonb: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if matches!(
        (jsonb, value),
        (false, Value::Json(_)) | (true, Value::JsonB(_))
    ) {
        return Ok(control.copy_value(value)?);
    }
    let node = match value {
        Value::Str(text) | Value::FixedChar(text) => {
            if !jsonb {
                lexical_access::inspect_document(
                    text,
                    uqa_core::json::JSONStringPolicy::PreserveEscapes,
                    control,
                )?;
                let (text, memory) = control.copy_text(text)?.into_parts();
                return Ok(control.finish(Value::Json(text), memory)?);
            }
            parsed::parse(text, control)?
        }
        Value::Json(text) if jsonb => parsed::parse(text, control)?,
        other => from_value(other, false, control)?,
    };
    let (text, memory) = writer::format(&node, jsonb, control)?.into_parts();
    Ok(control.finish(
        if jsonb {
            Value::JsonB(text)
        } else {
            Value::Json(text)
        },
        memory,
    )?)
}

pub(in crate::expr) fn format_value_as_json_with_control(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    writer::format(&from_value(value, false, control)?, false, control)
}

pub(in crate::expr) fn format_core_value_as_json_with_control(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    writer::format(&from_value(value, true, control)?, false, control)
}

pub(in crate::expr) fn utf8_lossy_with_control(
    bytes: &[u8],
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let mut output = ProductionString::new(*control);
    let mut start = 0;
    while start < bytes.len() {
        control.check()?;
        let end = start.saturating_add(4096).min(bytes.len());
        match std::str::from_utf8(&bytes[start..end]) {
            Ok(text) => {
                output.push_str(text)?;
                start = end;
            }
            Err(error) => {
                let valid_end = start + error.valid_up_to();
                output.push_str(
                    std::str::from_utf8(&bytes[start..valid_end]).expect("validated UTF-8 prefix"),
                )?;
                start = valid_end;
                if let Some(length) = error.error_len() {
                    output.push('�')?;
                    start += length;
                } else if end == bytes.len() {
                    output.push('�')?;
                    start = end;
                }
                // An incomplete code point at a chunk boundary is retried together with the next bytes.
            }
        }
    }
    Ok(output.finish()?)
}

fn parsed_or_string(
    text: &str,
    core_carrier: bool,
    control: &ProductionControl<'_>,
) -> Result<Node> {
    use uqa_core::json::JSONStringPolicy;
    let policy = if core_carrier {
        JSONStringPolicy::Unicode
    } else {
        JSONStringPolicy::NulFreeText
    };
    Ok(match parsed::parse_optional(text, policy, control)? {
        Some(value) => value,
        None => Node::String(control.copy_text(text)?),
    })
}

fn from_value(value: &Value, core_carrier: bool, control: &ProductionControl<'_>) -> Result<Node> {
    control.check()?;
    Ok(match value {
        Value::Null => Node::Null,
        Value::Extension(_) => return Err(crate::expr::missing_type_output()),
        Value::Enum(value) => return Err(crate::expr::catalog_output_required(value)),
        Value::Datum(value) => {
            return from_value(
                &*crate::expr::datums::read_with_control(value, control)?,
                core_carrier,
                control,
            )
        }
        Value::Void => Node::String(control.copy_text("")?),
        Value::Bool(value) => Node::Bool(*value),
        Value::Int(value) => Node::Number(control.format(format_args!("{value}"))?),
        Value::Float(value) if value.is_finite() => Node::Number(writer::scalar(value, control)?),
        Value::Float(value) => Node::String(control.copy_text(if value.is_nan() {
            "NaN"
        } else if value.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        })?),
        Value::Decimal(value) if core_carrier => {
            let text = value.to_sql_string_with_control(control)?;
            if let Some(value) = text.parse::<f64>().ok().filter(|value| value.is_finite()) {
                Node::Number(writer::scalar(&value, control)?)
            } else {
                Node::String(text)
            }
        }
        Value::Decimal(value) => {
            let text = value.to_sql_string_with_control(control)?;
            if value.is_nan() || value.is_infinite() {
                Node::String(text)
            } else {
                Node::Number(text)
            }
        }
        Value::Str(value) if core_carrier => parsed_or_string(value, core_carrier, control)?,
        Value::Str(value) => Node::String(control.copy_text(value)?),
        Value::FixedChar(value) => Node::String(control.copy_text(value.trim_end_matches(' '))?),
        Value::TupleIdentifier(value) => Node::String(control.format(format_args!("{value}"))?),
        Value::LogSequenceNumber(value) => Node::String(control.format(format_args!("{value}"))?),
        Value::BitString(value) => Node::String(crate::expr::bit_string::output_with_control(
            value, control,
        )?),
        Value::Bytes(bytes) if core_carrier => {
            Node::String(utf8_lossy_with_control(bytes, control)?)
        }
        Value::Bytes(bytes) => binary_node(bytes, control)?,
        Value::Temporal(value) if core_carrier => {
            Node::String(value.to_sql_string_with_control(control)?)
        }
        Value::Temporal(value) => {
            Node::String(super::super::conversion::temporal_json(value, control)?)
        }
        Value::Json(text) | Value::JsonB(text) => parsed_or_string(text, core_carrier, control)?,
        Value::Array(array) => array_node(
            array.elements(),
            core_carrier,
            array.element_type_oid(),
            control,
        )?,
        Value::LegacyVector(vector) => legacy_vector_node(vector, core_carrier, control)?,
        Value::List(values) => array_node(values, core_carrier, None, control)?,
        Value::Row(values) => {
            let mut fields = Values::new(control);
            for (index, value) in values.iter().enumerate() {
                let key = control.format(format_args!("{}", AnonymousFieldName(index)))?;
                fields.push(
                    Field {
                        key,
                        value: from_value(value, core_carrier, control)?,
                        ordinal: index,
                    },
                    control,
                )?;
            }
            normalize_fields(&mut fields, control)?;
            Node::Object(fields)
        }
        Value::Record(values) => object_node(
            values.iter().map(|(key, value)| (key.as_str(), value)),
            core_carrier,
            control,
        )?,
        Value::Map(values) => object_node(
            values.iter().map(|(key, value)| (key.as_str(), value)),
            core_carrier,
            control,
        )?,
    })
}

fn legacy_vector_node(
    vector: &uqa_core::LegacyVectorValue,
    core_carrier: bool,
    control: &ProductionControl<'_>,
) -> Result<Node> {
    if core_carrier || vector.kind() != uqa_core::LegacyVectorKind::Oid {
        return array_node(vector.elements(), core_carrier, None, control);
    }
    let mut nodes = Values::new(control);
    for value in vector.elements() {
        nodes.push(
            Node::String(super::super::conversion::value_to_string_with_control(
                value, control,
            )?),
            control,
        )?;
    }
    Ok(Node::Array(nodes))
}

fn binary_node(bytes: &[u8], control: &ProductionControl<'_>) -> Result<Node> {
    let mut text = ProductionString::new(*control);
    text.push_str("0x")?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]))?;
        text.push(char::from(HEX[usize::from(byte & 15)]))?;
    }
    Ok(Node::String(text.finish()?))
}

fn array_node(
    values: &[Value],
    core_carrier: bool,
    element_type_oid: Option<u32>,
    control: &ProductionControl<'_>,
) -> Result<Node> {
    let mut nodes = Values::new(control);
    for value in values {
        let node = match value {
            Value::List(values) => array_node(values, core_carrier, element_type_oid, control)?,
            Value::Float(value)
                if !core_carrier && element_type_oid == Some(700) && value.is_finite() =>
            {
                Node::Number(crate::expr::floating::format_real_with_control(
                    *value as f32,
                    control,
                )?)
            }
            value => from_value(value, core_carrier, control)?,
        };
        nodes.push(node, control)?;
    }
    Ok(Node::Array(nodes))
}

fn object_node<'a>(
    fields: impl IntoIterator<Item = (&'a str, &'a Value)>,
    core_carrier: bool,
    control: &ProductionControl<'_>,
) -> Result<Node> {
    let mut nodes = Values::new(control);
    for (ordinal, (key, value)) in fields.into_iter().enumerate() {
        let field = Field {
            key: control.copy_text(key)?,
            value: from_value(value, core_carrier, control)?,
            ordinal,
        };
        nodes.push(field, control)?;
    }
    normalize_fields(&mut nodes, control)?;
    Ok(Node::Object(nodes))
}

#[cfg(test)]
mod tests;

fn keys_equal(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> std::result::Result<bool, ValueRetentionError> {
    control.check()?;
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left
        .as_bytes()
        .chunks(4096)
        .zip(right.as_bytes().chunks(4096))
    {
        control.check()?;
        if left != right {
            return Ok(false);
        }
    }
    Ok(true)
}

fn field_index(
    fields: &[Field],
    key: &str,
    control: &ProductionControl<'_>,
) -> std::result::Result<Option<usize>, ValueRetentionError> {
    let mut start = 0;
    let mut end = fields.len();
    while start < end {
        let middle = start + (end - start) / 2;
        match compare_keys(&fields[middle].key, key, control)? {
            std::cmp::Ordering::Less => start = middle + 1,
            std::cmp::Ordering::Greater => end = middle,
            std::cmp::Ordering::Equal => return Ok(Some(middle)),
        }
    }
    control.check()?;
    Ok(None)
}

fn insert_field(
    fields: &mut Values<Field>,
    field: Field,
    control: &ProductionControl<'_>,
) -> Result<usize> {
    let mut start = 0;
    let mut end = fields.len();
    while start < end {
        let middle = start + (end - start) / 2;
        if compare_keys(&fields[middle].key, &field.key, control)?.is_lt() {
            start = middle + 1;
        } else {
            end = middle;
        }
    }
    fields.insert(start, field, control)?;
    Ok(start)
}

fn normalize_fields(
    fields: &mut Values<Field>,
    control: &ProductionControl<'_>,
) -> std::result::Result<(), ValueRetentionError> {
    uqa_core::ordering::sort_by_with_control(
        fields.as_mut_slice(),
        &mut || control.check(),
        |left, right, _| {
            Ok(compare_keys(&left.key, &right.key, control)?
                .then_with(|| right.ordinal.cmp(&left.ordinal)))
        },
    )?;
    let mut retained = 0;
    for index in 0..fields.len() {
        control.check()?;
        if retained == 0 || !keys_equal(&fields[retained - 1].key, &fields[index].key, control)? {
            fields.as_mut_slice().swap(retained, index);
            retained += 1;
        }
    }
    fields.truncate(retained);
    Ok(())
}

fn compare_keys(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> std::result::Result<std::cmp::Ordering, ValueRetentionError> {
    uqa_core::compare_bytes_with_control(left.as_bytes(), right.as_bytes(), control)
}

fn inline(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    Ok(control.finish(value, control.empty_reservation())?)
}

fn text_value(
    text: Produced<String>,
    jsonb: Option<bool>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (text, memory) = text.into_parts();
    Ok(control.finish(
        match jsonb {
            Some(true) => Value::JsonB(text),
            Some(false) => Value::Json(text),
            None => Value::Str(text),
        },
        memory,
    )?)
}

fn typed(node: &Node, jsonb: bool, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    text_value(writer::format(node, jsonb, control)?, Some(jsonb), control)
}

fn input(value: &Value, control: &ProductionControl<'_>) -> Result<Node> {
    parsed::parse(
        &super::super::conversion::value_to_string_with_control(value, control)?,
        control,
    )
}

pub(in crate::expr) use access::{
    contains, json_extract_operator_with_control, json_path_function_with_control,
};
pub(in crate::expr) use functions::{evaluate, exists};
#[cfg(test)]
pub(in crate::expr) use mutation::json_delete_with_control;
pub(in crate::expr) use mutation::{json_concat_with_control, json_delete_values_with_control};
pub(in crate::expr) use writer::quote_with_control;

/// Place written inputs into declared parameter order. Retained invocations
/// already own that mapping, including named calls in stored definitions.
fn argument_slots<'a, const N: usize>(
    function: crate::catalog::builtin_routines::JSONFunction,
    binding: Option<&crate::ast::FunctionBinding>,
    args: &'a [(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Result<[Option<&'a Value>; N]> {
    let entry = function.entry;
    let bad_call = || crate::expr::unknown_function_error(entry.name, args);
    if !((entry.argument_types.len() - entry.default_arguments)..=entry.argument_types.len())
        .contains(&args.len())
    {
        return Err(bad_call());
    }
    let mut slots = [None; N];
    if let Some(invocation) = binding.and_then(|b| b.invocation.as_deref()) {
        if invocation.argument_positions.len() != args.len() {
            return Err(bad_call());
        }
        for (&slot, (_, value)) in invocation.argument_positions.iter().zip(args) {
            *slots.get_mut(slot).ok_or_else(bad_call)? = Some(value);
        }
    } else if entry.argument_names.is_empty() {
        for (index, (name, value)) in args.iter().enumerate() {
            if name.is_some() {
                return Err(bad_call());
            }
            *slots.get_mut(index).ok_or_else(bad_call)? = Some(value);
        }
    } else {
        let selected =
            crate::expr::call_dispatch::select_slots(args, entry.argument_names, control)?
                .ok_or_else(bad_call)?;
        slots
            .get_mut(..selected.len())
            .ok_or_else(bad_call)?
            .copy_from_slice(&selected);
    }
    Ok(slots)
}
