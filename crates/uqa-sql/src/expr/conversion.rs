//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar coercion, checked numeric conversion, and vector/tensor decoding.

use super::{out_of_range, ArrayValue, DecimalValue, Result, SQLError, Value};

use uqa_core::memory::{Produced, ProductionControl, ProductionString, ProductionVec};

#[cfg(test)]
mod tests;

/// A value whose text is owned by the SQL catalog reached a context-free conversion. Catalog-aware callers render these carriers before delegating here.
pub fn catalog_output_required(value: &uqa_core::EnumValue) -> SQLError {
    SQLError::Internal(format!(
        "enum value of type OID {} requires catalog-aware output",
        value.type_oid()
    ))
}

/// A shell admits values returned by its declared functions, but never literal input.
pub fn shell_input_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: "cannot accept a value of a shell type".into(),
    }
}

/// A stored host value cannot be displayed without selecting a defined
/// type and its output routine in the invoking catalog.
pub fn missing_type_output() -> SQLError {
    SQLError::Routine {
        sqlstate: "42704".into(),
        message: "type has no defined output function".into(),
    }
}

/// Produce SQL text, including errors from type output functions.
pub fn value_to_string(value: &Value) -> Result<String> {
    value_to_string_with_control(value, &ProductionControl::uncontrolled())
        .map(|text| text.into_uncontrolled().expect("ordinary value text"))
}

pub(super) fn temporal_output(
    value: &uqa_core::TemporalValue,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    temporal_text(
        value,
        control,
        uqa_core::TemporalValue::to_sql_string_at_offset_with_control,
    )
}

pub(super) fn temporal_json(
    value: &uqa_core::TemporalValue,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    temporal_text(
        value,
        control,
        uqa_core::TemporalValue::to_json_string_at_offset_with_control,
    )
}

fn temporal_text(
    value: &uqa_core::TemporalValue,
    control: &ProductionControl<'_>,
    render: impl FnOnce(
        &uqa_core::TemporalValue,
        i32,
        &ProductionControl<'_>,
    ) -> std::result::Result<Produced<String>, uqa_core::ValueRetentionError>,
) -> Result<Produced<String>> {
    let offset = match value {
        uqa_core::TemporalValue::Interval { .. } => {
            return Ok(value.to_sql_string_in_interval_style_with_control(
                super::temporal_interval_style(),
                control,
            )?)
        }
        uqa_core::TemporalValue::TimestampTz { postgres_micros } if value.is_finite() => {
            super::temporal_time_zone()
                .offset_at_postgres_micros(*postgres_micros)
                .ok_or_else(|| super::datetime_out_of_range("timestamp"))?
        }
        _ => 0,
    };
    Ok(render(value, offset, control)?)
}

pub fn value_to_string_with_control(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    control.check()?;
    Ok(match value {
        Value::Null | Value::Void => control.copy_text("")?,
        Value::Int(value) => control.format(format_args!("{value}"))?,
        Value::Float(value) => uqa_core::format_float_pg_with_control(*value, control)?,
        Value::Decimal(value) => value.to_sql_string_with_control(control)?,
        Value::Str(value) | Value::Json(value) | Value::JsonB(value) => control.copy_text(value)?,
        Value::FixedChar(value) => control.copy_text(value.trim_end_matches(' '))?,
        Value::Bool(value) => control.copy_text(if *value { "true" } else { "false" })?,
        Value::Temporal(value) => temporal_output(value, control)?,
        Value::Array(value) => array_value_to_string_with_control(value, control)?,
        Value::LegacyVector(_) => {
            vector_value_to_string_with_control(value, control)?.expect("validated legacy vector")
        }
        Value::List(_) | Value::Map(_) => {
            return super::json::format_value_as_json_with_control(value, control)
        }
        Value::Row(values) => composite_value_to_string(values.iter(), control)?,
        Value::Record(fields) => {
            composite_value_to_string(fields.iter().map(|(_, value)| value), control)?
        }
        Value::Extension(_) => return Err(crate::expr::missing_type_output()),
        Value::Enum(value) => return Err(catalog_output_required(value)),
        Value::Datum(value) => {
            return value_to_string_with_control(
                &*super::datums::read_with_control(value, control)?,
                control,
            )
        }
        Value::Bytes(values) => bytea_to_string_with_control(values, control)?,
        Value::BitString(value) => super::bit_string::output_with_control(value, control)?,
        Value::TupleIdentifier(value) => control.format(format_args!("{value}"))?,
        Value::LogSequenceNumber(value) => control.format(format_args!("{value}"))?,
    })
}

pub(crate) fn bytea_to_string_with_control(
    values: &[u8],
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = ProductionString::new(*control);
    text.reserve(values.len().saturating_mul(2).saturating_add(2))?;
    text.push_str("\\x")?;
    for byte in values {
        text.push(char::from(HEX[usize::from(byte >> 4)]))?;
        text.push(char::from(HEX[usize::from(byte & 0xf)]))?;
    }
    Ok(text.finish()?)
}

/// `PostgreSQL`'s legacy vector text format separates values with spaces.
pub fn vector_value_to_string(value: &Value) -> Result<Option<String>> {
    vector_value_to_string_with_control(value, &ProductionControl::uncontrolled())
        .map(|text| text.map(|text| text.into_uncontrolled().expect("ordinary vector text")))
}

pub(crate) fn vector_value_to_string_with_control(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<String>>> {
    control.check()?;
    let elements = match value {
        Value::LegacyVector(vector) => {
            if !vector.has_vector_layout() {
                return Err(SQLError::Routine {
                    sqlstate: "42804".into(),
                    message: format!("array is not a valid {}", vector.kind().type_name()),
                });
            }
            vector.elements()
        }
        Value::List(elements) => elements.as_slice(),
        Value::Array(array) if array.dimensions().len() <= 1 => array.elements(),
        _ => return Ok(None),
    };
    let mut text = ProductionString::new(*control);
    for (index, value) in elements.iter().enumerate() {
        if index != 0 {
            text.push(' ')?;
        }
        text.push_str(&value_to_string_with_control(value, control)?)?;
    }
    Ok(Some(text.finish()?))
}

pub fn array_value_to_string(array: &ArrayValue) -> Result<String> {
    array_value_to_string_with_control(array, &ProductionControl::uncontrolled())
        .map(|text| text.into_uncontrolled().expect("ordinary array text"))
}

pub(super) fn array_value_to_string_with_control(
    array: &ArrayValue,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let mut text = ProductionString::new(*control);
    append_array(&mut text, array, control)?;
    Ok(text.finish()?)
}

fn append_array(
    text: &mut ProductionString<'_>,
    array: &ArrayValue,
    control: &ProductionControl<'_>,
) -> Result<()> {
    if !array.elements().is_empty() && array.lower_bounds().iter().any(|lower| *lower != 1) {
        for (lower, length) in array.lower_bounds().iter().zip(array.dimensions()) {
            let upper = i64::from(*lower) + i64::try_from(*length).unwrap_or(i64::MAX) - 1;
            text.push_str(&control.format(format_args!("[{lower}:{upper}]"))?)?;
        }
        text.push('=')?;
    }
    append_array_elements(text, array.elements(), control)
}

fn append_array_elements(
    text: &mut ProductionString<'_>,
    elements: &[Value],
    control: &ProductionControl<'_>,
) -> Result<()> {
    text.push('{')?;
    for (index, value) in elements.iter().enumerate() {
        if index != 0 {
            text.push(',')?;
        }
        match value {
            Value::Null => text.push_str("NULL")?,
            Value::Bool(value) => text.push_str(if *value { "t" } else { "f" })?,
            Value::List(values) => append_array_elements(text, values, control)?,
            other => {
                let value = container_field_to_string(other, control)?;
                let mut quoted = value.is_empty() || value.eq_ignore_ascii_case("null");
                for character in value.chars() {
                    control.check()?;
                    quoted |= (character.is_ascii() && character.is_whitespace())
                        || matches!(character, ',' | '{' | '}' | '"' | '\\');
                }
                append_escaped(text, &value, quoted, false)?;
            }
        }
    }
    text.push('}')?;
    Ok(())
}

fn composite_value_to_string<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let mut text = ProductionString::new(*control);
    text.push('(')?;
    for (index, value) in values.into_iter().enumerate() {
        if index != 0 {
            text.push(',')?;
        }
        if matches!(value, Value::Null) {
            continue;
        }
        let value = container_field_to_string(value, control)?;
        let mut quoted = value.is_empty();
        for byte in value.bytes() {
            control.check()?;
            quoted |=
                matches!(byte, b',' | b'(' | b')' | b'"' | b'\\') || byte.is_ascii_whitespace();
        }
        append_escaped(&mut text, &value, quoted, true)?;
    }
    text.push(')')?;
    Ok(text.finish()?)
}

/// Container fields use type output, preserving bpchar padding independently of scalar text coercion.
fn container_field_to_string(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    match value {
        Value::Bool(value) => Ok(control.copy_text(if *value { "t" } else { "f" })?),
        Value::FixedChar(value) => Ok(control.copy_text(value)?),
        Value::Datum(value) => {
            container_field_to_string(&*super::datums::read_with_control(value, control)?, control)
        }
        other => value_to_string_with_control(other, control),
    }
}

fn append_escaped(
    text: &mut ProductionString<'_>,
    value: &str,
    quoted: bool,
    composite: bool,
) -> Result<()> {
    if !quoted {
        text.push_str(value)?;
        return Ok(());
    }
    text.push('"')?;
    for character in value.chars() {
        if character == '\\' || (character == '"' && !composite) {
            text.push('\\')?;
        }
        if character == '"' && composite {
            text.push('"')?;
        }
        text.push(character)?;
    }
    text.push('"')?;
    Ok(())
}

pub(super) fn float1_with_control<F: FnOnce(f64) -> f64>(
    args: &[Value],
    name: &str,
    f: F,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    control.check()?;
    if args.len() != 1 {
        return Err(SQLError::TypeMismatch(format!("{name} takes 1 arg")));
    }
    if matches!(args[0], Value::Null) {
        return Ok(Value::Null);
    }
    Ok(Value::Float(f(to_f64_with_control(&args[0], control)?)))
}

pub(super) fn to_i64(v: &Value) -> Result<i64> {
    to_i64_with_control(v, &ProductionControl::uncontrolled())
}

pub(super) fn to_i64_with_control(v: &Value, control: &ProductionControl<'_>) -> Result<i64> {
    if let Value::Datum(datum) = v {
        return to_i64_with_control(&*super::datums::read_with_control(datum, control)?, control);
    }
    control.check()?;
    match v {
        Value::Int(n) => Ok(*n),
        Value::Float(f) => float_to_i64_trunc(*f),
        Value::Decimal(d) => d
            .to_i64_trunc_with_control(control)?
            .ok_or_else(|| SQLError::TypeMismatch(format!("cannot cast {v:?} to integer"))),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Str(s) | Value::FixedChar(s) => s
            .trim()
            .parse()
            .map_err(|_| SQLError::TypeMismatch(format!("cannot parse {s:?} as integer"))),
        other => Err(SQLError::TypeMismatch(format!(
            "expected integer, got {other:?}"
        ))),
    }
}

pub(super) fn nonnegative_usize(value: i64, label: &str) -> Result<usize> {
    usize::try_from(value).map_err(|_| SQLError::Routine {
        sqlstate: "22003".into(),
        message: format!("{label} exceeds the platform addressable range"),
    })
}

pub(super) fn allocation_error(label: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "53200".into(),
        message: format!("{label} result exceeds available memory"),
    }
}

pub(crate) fn to_f64(v: &Value) -> Result<f64> {
    to_f64_with_control(v, &ProductionControl::uncontrolled())
}

pub(crate) fn to_f64_with_control(v: &Value, control: &ProductionControl<'_>) -> Result<f64> {
    if let Value::Datum(datum) = v {
        return to_f64_with_control(&*super::datums::read_with_control(datum, control)?, control);
    }
    super::floating::to_float_with_control(v, super::FloatWidth::DoublePrecision, control)
}

/// The error `numeric_in` reports for text it cannot read.
#[must_use]
pub fn invalid_numeric_input(text: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!("invalid input syntax for type numeric: \"{text}\""),
    }
}

pub(super) fn to_decimal(value: &Value) -> Result<DecimalValue> {
    to_decimal_with_control(value, &ProductionControl::uncontrolled())?
        .into_uncontrolled()
        .map_err(|_| SQLError::Internal("ordinary numeric production owner".into()))
}

pub(super) fn to_decimal_with_control(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<DecimalValue>> {
    control.check()?;
    match value {
        Value::Datum(datum) => {
            to_decimal_with_control(&*super::datums::read_with_control(datum, control)?, control)
        }
        Value::Decimal(value) => Ok(value.clone_with_control(control)?),
        Value::Int(value) => Ok(DecimalValue::from_i64_with_control(*value, control)?),
        Value::Bool(value) => Ok(DecimalValue::from_i64_with_control(
            i64::from(*value),
            control,
        )?),
        Value::Float(number) => DecimalValue::from_f64_lossy_with_control(*number, control)?
            .ok_or_else(|| SQLError::TypeMismatch(format!("cannot cast {value:?} to numeric"))),
        Value::Str(text) | Value::FixedChar(text) => {
            DecimalValue::parse_with_control(text, control)?
                .ok_or_else(|| invalid_numeric_input(text))
        }
        other => Err(SQLError::TypeMismatch(format!(
            "expected number, got {other:?}"
        ))),
    }
}

pub(super) fn float_to_i64_trunc(value: f64) -> Result<i64> {
    if !value.is_finite() || value < i64::MIN as f64 || value >= 9_223_372_036_854_775_808.0 {
        return Err(out_of_range("bigint"));
    }
    Ok(value.trunc() as i64)
}

pub(super) fn float_to_i64_rounded(value: f64, type_name: &str) -> Result<i64> {
    let rounded = value.round();
    if !rounded.is_finite() || rounded < i64::MIN as f64 || rounded >= 9_223_372_036_854_775_808.0 {
        return Err(out_of_range(type_name));
    }
    Ok(rounded as i64)
}

pub(super) fn gcd_i64(a: i64, b: i64) -> Result<i64> {
    let mut a = a.unsigned_abs();
    let mut b = b.unsigned_abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    i64::try_from(a).map_err(|_| out_of_range("bigint"))
}

/// Coerce a [`Value`] into a `Vec<f32>` if it is a homogeneous numeric
/// list (used to read vector literals from `ARRAY[...]` or `$N` Vector
/// params).
pub fn value_to_vector(v: &Value) -> Result<Vec<f32>> {
    value_to_vector_with_control(v, &ProductionControl::uncontrolled())?
        .into_uncontrolled()
        .map_err(|_| SQLError::Internal("ordinary vector owner".into()))
}

pub fn value_to_vector_with_control(
    v: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<f32>>> {
    let items = vector_items(v)?;
    let mut out = ProductionVec::new(*control);
    out.reserve(items.len())?;
    for item in items {
        out.push_copy(vector_element_with_control(item, control)?)?;
    }
    Ok(out.finish()?)
}

pub(crate) fn vector_items(v: &Value) -> Result<&[Value]> {
    match v {
        Value::List(items) => Ok(items.as_slice()),
        Value::Array(array) if array.dimensions().len() <= 1 => Ok(array.elements()),
        Value::Array(array) => Err(SQLError::TypeMismatch(format!(
            "expected one-dimensional vector input, got {} dimensions",
            array.dimensions().len()
        ))),
        other => Err(SQLError::TypeMismatch(format!(
            "expected vector (numeric array), got {other:?}"
        ))),
    }
}

pub(crate) fn vector_element(item: &Value) -> Result<f32> {
    vector_element_with_control(item, &ProductionControl::uncontrolled())
}

pub(crate) fn vector_element_with_control(
    item: &Value,
    control: &ProductionControl<'_>,
) -> Result<f32> {
    control.check()?;
    match item {
        Value::Float(f) => numeric_f64_to_f32(*f, item),
        Value::Int(i) => Ok(*i as f32),
        Value::Decimal(d) => numeric_f64_to_f32(
            d.to_f64_with_control(control)?.ok_or_else(|| {
                SQLError::TypeMismatch(format!("vector element must fit f32, got {item:?}"))
            })?,
            item,
        ),
        other => Err(SQLError::TypeMismatch(format!(
            "vector element must be numeric, got {other:?}"
        ))),
    }
}

pub(super) fn numeric_f64_to_f32(value: f64, source: &Value) -> Result<f32> {
    if !value.is_finite() || value < -(f32::MAX as f64) || value > f32::MAX as f64 {
        return Err(SQLError::TypeMismatch(format!(
            "vector element must be finite and fit f32, got {source:?}"
        )));
    }
    Ok(value as f32)
}

/// Coerce a [`Value`] into a tensor: an array of homogeneous numeric
/// vectors. Used by `TENSOR(N)` columns to store chunk embeddings for one
/// row while still indexing each vector element.
pub fn value_to_tensor(v: &Value) -> Result<Vec<Vec<f32>>> {
    value_to_tensor_with_control(v, &ProductionControl::uncontrolled())?
        .into_uncontrolled()
        .map_err(|_| SQLError::Internal("ordinary tensor owner".into()))
}

pub fn value_to_tensor_with_control(
    v: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Vec<f32>>>> {
    let items = tensor_items(v)?;
    let mut out = ProductionVec::new(*control);
    out.reserve(items.len())?;
    for item in items {
        out.push_produced(value_to_vector_with_control(item, control)?)?;
    }
    Ok(out.finish()?)
}

pub(crate) fn tensor_items(v: &Value) -> Result<&[Value]> {
    match v {
        Value::List(items) => Ok(items.as_slice()),
        Value::Array(array) if array.dimensions().is_empty() || array.dimensions().len() == 2 => {
            Ok(array.elements())
        }
        Value::Array(array) => Err(SQLError::TypeMismatch(format!(
            "expected two-dimensional tensor input, got {} dimensions",
            array.dimensions().len()
        ))),
        other => Err(SQLError::TypeMismatch(format!(
            "expected tensor (array of numeric arrays), got {other:?}"
        ))),
    }
}

pub(super) fn character_count(text: &str, control: &ProductionControl<'_>) -> Result<usize> {
    let mut count = 0;
    for _ in text.chars() {
        control.check()?;
        count += 1;
    }
    Ok(count)
}

/// Byte offsets of two zero-based character positions, clipped to the length of the text.
pub(super) fn character_offsets(
    text: &str,
    first: usize,
    last: usize,
    control: &ProductionControl<'_>,
) -> Result<(usize, usize)> {
    let mut start = text.len();
    let mut end = text.len();
    let stop = first.max(last);
    for (ordinal, (byte, _)) in text.char_indices().enumerate() {
        control.check()?;
        if ordinal == first {
            start = byte;
        }
        if ordinal == last {
            end = byte;
        }
        if ordinal == stop {
            break;
        }
    }
    Ok((start, end))
}

/// The text of an argument: borrowed where the value holds text, and otherwise written as its cast to `text` writes it, so a call admits no second copy of a text argument.
pub(super) fn argument_text<'v>(
    value: &'v Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<std::borrow::Cow<'v, str>>> {
    control.check()?;
    if let Value::Str(text) = value {
        return control
            .finish(
                std::borrow::Cow::Borrowed(text.as_str()),
                control.empty_reservation(),
            )
            .map_err(Into::into);
    }
    let (text, memory) = value_to_string_with_control(value, control)?.into_parts();
    control
        .finish(std::borrow::Cow::Owned(text), memory)
        .map_err(Into::into)
}
