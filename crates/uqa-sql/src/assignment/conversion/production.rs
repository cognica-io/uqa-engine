//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Assignment conversion preserves admitted inputs while their replacements are produced.

use super::{
    array_scalar_type, column_type_name, validate_vector_dimensions, ColumnType, SQLError,
};
use crate::expr::composites::AnonymousFieldName;
use crate::expr::{
    cast_value_from_with_control, parse_pg_array_literal_with_control,
    value_to_tensor_with_control, value_to_text_with_control, value_to_vector_with_control,
};
use uqa_core::{
    memory::{MemoryReservation, Produced, ProductionControl, ProductionString, ProductionVec},
    ArrayValue, DecimalValue, Value,
};

mod dense_input;

type Result<T> = std::result::Result<T, SQLError>;

/// Preserve already admitted carriers without repeating their input function; new text input still follows the selected conversion.
pub fn convert_value_to_column_type_from_with_control(
    value: Produced<Value>,
    ty: &ColumnType,
    source: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let (value, memory) = value.into_parts();
    let value = control.finish(value, memory)?;
    if super::physical_identity(&value, source, ty)
        || source.is_some_and(|source| super::same_catalog_value_type(source, ty))
    {
        return super::normalize_legacy_vector_carrier_with_control(&value, ty, control)
            .map(|normalized| normalized.unwrap_or(value));
    }
    if let (
        ColumnType::Numeric { .. },
        Some(source @ (ColumnType::Real | ColumnType::DoublePrecision)),
    ) = (ty, source)
    {
        if let Some(cast) = crate::expr::NumericCast::select(source, ty) {
            return cast.evaluate(&value, control);
        }
    }
    if let (
        ColumnType::InternalChar
        | ColumnType::Oid
        | ColumnType::Xid
        | ColumnType::CommandId
        | ColumnType::LogSequenceNumber
        | ColumnType::TupleIdentifier,
        Some(source),
    ) = (ty, source)
    {
        let name = source.catalog_name_with_control(control)?;
        let target = ty.catalog_name_with_control(control)?;
        return cast_value_from_with_control(&value, &target, Some(&name), control);
    }
    convert_value_to_column_type_with_control(value, ty, control)
}

pub fn convert_value_to_column_type_with_control(
    value: Produced<Value>,
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    convert_value(value, ty, control, Destination::Column)
}

/// Coerce to the selected parameter's domain. A callback consumes logical
/// values, including when the expression read a stored base-type datum.
pub fn convert_value_to_argument_with_control(
    value: Produced<Value>,
    ty: &ColumnType,
    catalog: &dyn crate::expr::EngineHook,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    convert_value(value, ty, control, Destination::Argument(catalog))
}

enum Destination<'a> {
    Column,
    Argument(&'a dyn crate::expr::EngineHook),
}

#[expect(
    clippy::too_many_lines,
    reason = "assignment matrix preserves conversion and validation order"
)]
fn convert_value(
    value: Produced<Value>,
    ty: &ColumnType,
    control: &ProductionControl<'_>,
    destination: Destination<'_>,
) -> Result<Produced<Value>> {
    let (value, memory) = value.into_parts();
    let value = control.finish(value, memory)?;
    if matches!(&*value, Value::Null) {
        return Ok(value);
    }
    let decoded = if let Value::Datum(datum) = &*value {
        if crate::catalog::type_metadata::builtin_scalar_type(datum.type_oid()).is_some()
            || crate::catalog::type_metadata::builtin_array_element(datum.type_oid()).is_some()
        {
            Some(crate::expr::datums::read_with_control(datum, control)?)
        } else {
            None
        }
    } else {
        None
    };
    let value = decoded.unwrap_or(value);
    match ty {
        ColumnType::Named(name) => Err(SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("type \"{name}\" does not exist"),
        }),
        ColumnType::Base(reference) => match &*value {
            Value::Datum(datum) if datum.type_oid() == reference.oid => match destination {
                Destination::Column => Ok(value),
                Destination::Argument(catalog) => {
                    crate::expr::datums::read_with_catalog_and_control(
                        datum,
                        Some(catalog),
                        control,
                    )
                }
            },
            Value::Extension(typed) if typed.identity().ty.object() == reference.object_id => {
                match destination {
                    Destination::Column => {
                        crate::expr::datums::store_extension(reference, typed, control)
                    }
                    Destination::Argument(_) => Ok(value),
                }
            }
            _ => Err(SQLError::Routine {
                sqlstate: "42804".into(),
                message: format!("value does not belong to type {}", ty.display_name()),
            }),
        },
        ColumnType::Shell(reference) => match &*value {
            Value::Extension(typed) if typed.identity().ty.object() == reference.object_id => {
                Ok(value)
            }
            _ => Err(crate::expr::shell_input_error()),
        },
        // Label input needs the catalog; catalog-aware assignment converts text before this context-free step.
        ColumnType::Enum(reference) => match &*value {
            Value::Enum(label) if label.type_oid() == reference.oid => Ok(value),
            _ => Err(SQLError::Internal(format!(
                "enum input for type OID {} requires catalog-aware conversion",
                reference.oid
            ))),
        },
        // Composite input and coercion need the attributes; catalog-aware assignment converts rows and text before this context-free step.
        ColumnType::Composite(reference) => match &*value {
            Value::Record(_) => Ok(value),
            _ => Err(SQLError::Internal(format!(
                "composite input for type OID {} requires catalog-aware conversion",
                reference.oid
            ))),
        },
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            match &*value {
                Value::Datum(datum) if datum.type_oid() == reference.oid => Ok(value),
                _ => Err(SQLError::Internal(format!(
                    "range input for type OID {} requires catalog-aware conversion",
                    reference.oid
                ))),
            }
        }
        ColumnType::SmallInteger => cast_value_from_with_control(&value, "smallint", None, control),
        ColumnType::Integer => cast_value_from_with_control(&value, "integer", None, control),
        ColumnType::BigInteger => cast_value_from_with_control(&value, "bigint", None, control),
        // `oidin` reads the text, so its diagnostics name `oid`.
        ColumnType::Oid => cast_value_from_with_control(&value, "oid", None, control),
        ColumnType::TupleIdentifier | ColumnType::LogSequenceNumber => {
            cast_value_from_with_control(&value, column_type_name(ty), None, control)
        }
        ColumnType::Xid | ColumnType::CommandId => {
            let target = column_type_name(ty);
            let source = matches!(&*value, Value::Int(_)).then_some(target);
            cast_value_from_with_control(&value, target, source, control)
        }
        ColumnType::Boolean => match &*value {
            Value::Bool(_) => Ok(value),
            Value::Str(text) => {
                let boolean = parse_boolean_text(text)
                    .ok_or_else(|| crate::expr::invalid_boolean_input(text))?;
                Ok(control.finish(Value::Bool(boolean), control.empty_reservation())?)
            }
            other => Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to boolean"
            ))),
        },
        ColumnType::Void => Ok(control.finish(Value::Void, control.empty_reservation())?),
        ColumnType::Text | ColumnType::RefCursor | ColumnType::Varchar(None) => {
            text_value(value_to_text_with_control(&value, control)?, false, control)
        }
        ColumnType::Name => cast_value_from_with_control(&value, "name", None, control),
        ColumnType::Uuid => cast_value_from_with_control(&value, "uuid", None, control),
        ColumnType::Inet => cast_value_from_with_control(
            &value,
            crate::catalog::operators::OperandType::Inet.catalog_name(),
            None,
            control,
        ),
        ColumnType::Point => cast_value_from_with_control(
            &value,
            crate::catalog::operators::OperandType::Point.catalog_name(),
            None,
            control,
        ),
        ColumnType::JSONPath => cast_value_from_with_control(
            &value,
            crate::catalog::operators::OperandType::JSONPath.catalog_name(),
            None,
            control,
        ),
        ColumnType::Varchar(Some(length)) => character_value(&value, *length, false, control),
        ColumnType::Bpchar => {
            text_value(value_to_text_with_control(&value, control)?, true, control)
        }
        ColumnType::Character(length) => character_value(&value, *length, true, control),
        ColumnType::Real => cast_value_from_with_control(&value, "real", None, control),
        ColumnType::DoublePrecision => {
            cast_value_from_with_control(&value, "double precision", None, control)
        }
        ColumnType::Numeric { precision, scale } => {
            numeric_value(value, *precision, *scale, control)
        }
        ColumnType::JSON => cast_value_from_with_control(&value, "json", None, control),
        ColumnType::Xml => cast_value_from_with_control(&value, "xml", None, control),
        ColumnType::TSVector | ColumnType::TSQuery => {
            cast_value_from_with_control(&value, column_type_name(ty), None, control)
        }
        ColumnType::JSONB => cast_value_from_with_control(&value, "jsonb", None, control),
        ColumnType::Bit(length) | ColumnType::VarBit(length) => {
            use crate::expr::bit_string::{input_with_control, BitStringKind};
            let kind = if matches!(ty, ColumnType::Bit(_)) {
                BitStringKind::Fixed
            } else {
                BitStringKind::Varying
            };
            let modifier = length.map_or(-1, |length| length as i32);
            match &*value {
                Value::BitString(bits) => {
                    kind.check_length(bits.bit_len(), modifier)?;
                    Ok(value)
                }
                Value::Str(text) | Value::FixedChar(text) => {
                    let (bits, memory) =
                        input_with_control(text, kind, modifier, control)?.into_parts();
                    Ok(control.finish(Value::BitString(bits), memory)?)
                }
                other => Err(SQLError::TypeMismatch(format!(
                    "cannot assign {other:?} to {}",
                    ty.regtype_name()
                ))),
            }
        }
        // Text reaches a bytea column through its input function, `byteain`, which decodes the hex and escape formats; no other type has an assignment cast to bytea.
        ColumnType::Bytea => match &*value {
            Value::Bytes(_) => Ok(value),
            Value::Str(_) | Value::FixedChar(_) => {
                cast_value_from_with_control(&value, "bytea", Some("text"), control)
            }
            other => Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to bytea"
            ))),
        },
        ColumnType::InternalChar => {
            let text = value_to_text_with_control(&value, control)?;
            Ok(crate::expr::internal_char::carrier_with_control(
                crate::expr::internal_char::input_byte(&text),
                control,
            )?)
        }
        ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regclass
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary
        | ColumnType::Regnamespace
        | ColumnType::Regtype
        | ColumnType::ACLItem => {
            if matches!(&*value, Value::Int(_) | Value::Str(_)) {
                Ok(value)
            } else {
                text_value(value_to_text_with_control(&value, control)?, false, control)
            }
        }
        ColumnType::PgNodeTree => {
            cast_value_from_with_control(&value, "pg_node_tree", None, control)
        }
        ColumnType::Statistics(kind) => {
            cast_value_from_with_control(&value, kind.type_name(), None, control)
        }
        ColumnType::Regrole => match &*value {
            Value::Int(number) => {
                u32::try_from(*number).map_err(|_| {
                    SQLError::TypeMismatch(format!(
                        "value {number} is out of range for type regrole"
                    ))
                })?;
                Ok(value)
            }
            Value::Str(_) | Value::FixedChar(_) => Err(SQLError::Internal(
                "regrole name conversion requires catalog resolution".into(),
            )),
            other => Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to regrole"
            ))),
        },
        ColumnType::Int2Vector | ColumnType::OidVector => {
            let name = column_type_name(ty);
            if matches!(&*value, Value::LegacyVector(vector) if vector.kind().type_name() == name) {
                Ok(value)
            } else {
                cast_value_from_with_control(&value, name, None, control)
            }
        }
        ColumnType::Pseudo(pseudo) => Err(SQLError::TypeMismatch(format!(
            "cannot store a value of type {}",
            pseudo.name()
        ))),
        ColumnType::AnyArray => {
            if value.array_view().is_some() {
                Ok(value)
            } else {
                Err(SQLError::TypeMismatch(format!(
                    "cannot cast {:?} to anyarray",
                    *value
                )))
            }
        }
        ColumnType::Record => match &*value {
            Value::Record(_) => Ok(value),
            Value::Row(_) => record_value(value, control),
            other => Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to record"
            ))),
        },
        ColumnType::Array(element) => array_value(value, element, control),
        ColumnType::Date
        | ColumnType::Time
        | ColumnType::TimePrecision(_)
        | ColumnType::TimeTz
        | ColumnType::TimeTzPrecision(_)
        | ColumnType::Timestamp
        | ColumnType::TimestampPrecision(_)
        | ColumnType::TimestampTz
        | ColumnType::TimestampTzPrecision(_)
        | ColumnType::Interval
        | ColumnType::IntervalWithFields { .. } => {
            let name = ty.sql_name_with_control(control)?;
            match destination {
                Destination::Argument(catalog) => {
                    crate::expr::cast_value_with_type_resolution_with_control(
                        &value,
                        None,
                        &name,
                        Some(catalog),
                        control,
                    )
                }
                Destination::Column => cast_value_from_with_control(&value, &name, None, control),
            }
        }
        ColumnType::Range(subtype) => {
            cast_value_from_with_control(&value, subtype.range_name(), None, control)
        }
        ColumnType::Multirange(subtype) => {
            cast_value_from_with_control(&value, subtype.multirange_name(), None, control)
        }
        ColumnType::Vector(dimensions) => convert_vector_with_control(&value, *dimensions, control),
        ColumnType::Tensor(dimensions) => convert_tensor_with_control(&value, *dimensions, control),
        ColumnType::Domain { oid, .. }
            if crate::catalog::AGEBaseType::from_oid(*oid)
                == Some(crate::catalog::AGEBaseType::Value) =>
        {
            let input = if let Some(text) = uqa_core::agtype::rendered(&value) {
                uqa_core::agtype::render(&uqa_core::agtype::decode_text(text)?)
            } else {
                uqa_core::agtype::render(&value)
            };
            Ok(control.retain_external_value(Value::Str(input))?)
        }
        ColumnType::Domain { base, .. } => {
            convert_value_to_column_type_with_control(value, base, control)
        }
    }
}

/// Assignment and explicit casts share the finite float32 conversion and declared dimension check.
pub(crate) fn convert_vector_with_control(
    value: &Value,
    dimensions: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let vector = match value {
        Value::Str(text) => dense_input::vector(text, control)?,
        _ => value_to_vector_with_control(value, control)?,
    };
    validate_vector_dimensions(dimensions, vector.len())?;
    vector_value(&vector, control)
}

pub(crate) fn convert_tensor_with_control(
    value: &Value,
    dimensions: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let tensor = match value {
        Value::Str(text) => dense_input::tensor(text, control)?,
        _ => value_to_tensor_with_control(value, control)?,
    };
    for vector in &*tensor {
        control.check()?;
        validate_vector_dimensions(dimensions, vector.len())?;
    }
    let mut output = ProductionVec::new(*control);
    output.reserve(tensor.len())?;
    for vector in &*tensor {
        output.push_produced(vector_value(vector, control)?)?;
    }
    let (values, memory) = output.finish()?.into_parts();
    Ok(control.finish(Value::List(values), memory)?)
}

fn numeric_value(
    value: Produced<Value>,
    precision: Option<u32>,
    scale: Option<i32>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let decimal = match &*value {
        Value::Decimal(_) => {
            let (Value::Decimal(value), memory) = value.into_parts() else {
                unreachable!();
            };
            control.finish(value, memory)?
        }
        Value::Int(number) => DecimalValue::from_i64_with_control(*number, control)?,
        Value::Bool(boolean) => DecimalValue::from_i64_with_control(i64::from(*boolean), control)?,
        Value::Float(number) => DecimalValue::from_double_precision_with_control(*number, control)?
            .ok_or_else(|| SQLError::TypeMismatch(format!("cannot cast {number:?} to numeric")))?,
        Value::Str(text) => DecimalValue::parse_with_control(text, control)?
            .ok_or_else(|| crate::expr::invalid_numeric_input(text))?,
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to numeric"
            )))
        }
    };
    let rounded = match scale {
        Some(scale) => decimal
            .round_to_scale_with_control(scale, control)?
            .ok_or_else(|| {
                SQLError::TypeMismatch(format!("cannot round numeric to scale {scale}"))
            })?,
        None => decimal,
    };
    if let Some(precision) = precision {
        let scale = scale.unwrap_or(0);
        if !rounded.fits_precision_with_control(precision, scale, control)? {
            return Err(numeric_field_overflow(precision, scale));
        }
    }
    let (decimal, memory) = rounded.into_parts();
    Ok(control.finish(Value::Decimal(decimal), memory)?)
}

fn text_value(
    text: Produced<String>,
    fixed: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (text, memory) = text.into_parts();
    Ok(control.finish(
        if fixed {
            Value::FixedChar(text)
        } else {
            Value::Str(text)
        },
        memory,
    )?)
}

fn character_value(
    value: &Value,
    length: u32,
    fixed: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let name = if fixed {
        "character"
    } else {
        "character varying"
    };
    let length = usize::try_from(length).map_err(|_| {
        SQLError::TypeMismatch(format!(
            "{name} length {length} exceeds the platform addressable range"
        ))
    })?;
    let text = value_to_text_with_control(value, control)?;
    let mut count = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        control.check()?;
        if count < length {
            count += 1;
            end = index + character.len_utf8();
        } else if character != ' ' {
            return Err(SQLError::Routine {
                sqlstate: "22001".into(),
                message: format!("value too long for type {name}({length})"),
            });
        }
    }
    let mut output = ProductionString::from_produced(text, *control)?;
    output.truncate(end)?;
    if fixed {
        for _ in count..length {
            output.push(' ')?;
        }
    }
    text_value(output.finish()?, fixed, control)
}

fn array_value(
    value: Produced<Value>,
    element: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let array = match &*value {
        Value::Array(_) => {
            let (Value::Array(array), memory) = value.into_parts() else {
                unreachable!();
            };
            control.finish(array, memory)?
        }
        Value::LegacyVector(_) => {
            let (Value::LegacyVector(vector), memory) = value.into_parts() else {
                unreachable!();
            };
            control.finish(vector.into_array(), memory)?
        }
        Value::List(_) => {
            let (Value::List(elements), memory) = value.into_parts() else {
                unreachable!();
            };
            ArrayValue::try_new_with_control(control.finish(elements, memory)?, control)?
                .ok_or_else(array_shape_error)?
        }
        Value::Str(text) => parse_pg_array_literal_with_control(text, control)?,
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to {}[]",
                column_type_name(element)
            )))
        }
    };
    let converted = array_elements(array.elements(), array_scalar_type(element), control)?;
    let mut bounds = ProductionVec::new(*control);
    bounds.reserve(array.lower_bounds().len())?;
    for bound in array.lower_bounds() {
        bounds.push_copy(*bound)?;
    }
    let array = ArrayValue::with_lower_bounds_with_control(converted, bounds.finish()?, control)?
        .ok_or_else(array_shape_error)?;
    let (array, memory) = array.into_parts();
    let oid = crate::catalog::type_metadata::pg_type_oid(array_scalar_type(element)) as u32;
    Ok(control.finish(Value::Array(array.with_element_type_oid(Some(oid))), memory)?)
}

fn array_elements(
    values: &[Value],
    element: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Value>>> {
    let mut output = ProductionVec::new(*control);
    output.reserve(values.len())?;
    for value in values {
        let value = match value {
            Value::List(values) => {
                let (values, memory) = array_elements(values, element, control)?.into_parts();
                control.finish(Value::List(values), memory)?
            }
            scalar => convert_value_to_column_type_with_control(
                control.copy_value(scalar)?,
                element,
                control,
            )?,
        };
        output.push_produced(value)?;
    }
    Ok(output.finish()?)
}

fn array_shape_error() -> SQLError {
    SQLError::TypeMismatch("multidimensional arrays must have matching dimensions".into())
}

fn record_value(
    value: Produced<Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let Value::Row(source) = &*value else {
        unreachable!();
    };
    // A record identity conversion must retain the producing expression's descriptor.
    if source.field_types().is_some() {
        return Ok(value);
    }
    let mut records = ProductionVec::new(*control);
    records.reserve(source.len())?;
    for index in 0..source.len() {
        let (name, memory) = control
            .format(format_args!("{}", AnonymousFieldName(index)))?
            .into_parts();
        records.push_produced(control.finish((name, Value::Null), memory)?)?;
    }
    let (records, records_memory) = records.finish()?.into_parts();
    let (Value::Row(source), source_memory) = value.into_parts() else {
        unreachable!();
    };
    let old_buffer_bytes =
        source.capacity() * size_of::<Value>() + uqa_core::RowValue::retained_header_bytes();
    let mut parts = RecordParts {
        source: source.into_values(),
        records,
        memory: control.combine(source_memory, records_memory),
    };
    for ((_, destination), source) in parts.records.iter_mut().zip(parts.source) {
        control.check()?;
        *destination = source;
    }
    if let Some(memory) = &mut parts.memory {
        drop(memory.split(old_buffer_bytes));
    }
    let (record, memory) = uqa_core::RecordValue::with_control(
        control.finish(parts.records, parts.memory)?,
        None,
        control,
    )?
    .into_parts();
    Ok(control.finish(Value::Record(record), memory)?)
}

struct RecordParts {
    source: Vec<Value>,
    records: Vec<(String, Value)>,
    memory: Option<MemoryReservation>,
}

fn vector_value(vector: &[f32], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let mut output = ProductionVec::new(*control);
    output.reserve(vector.len())?;
    for value in vector {
        output.push_produced(
            control.finish(Value::Float(f64::from(*value)), control.empty_reservation())?,
        )?;
    }
    let (values, memory) = output.finish()?.into_parts();
    Ok(control.finish(Value::List(values), memory)?)
}

fn parse_boolean_text(text: &str) -> Option<bool> {
    let text = text.trim();
    if ["true", "t", "yes", "y", "on", "1"]
        .iter()
        .any(|candidate| text.eq_ignore_ascii_case(candidate))
    {
        Some(true)
    } else if ["false", "f", "no", "n", "off", "0"]
        .iter()
        .any(|candidate| text.eq_ignore_ascii_case(candidate))
    {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;

/// `apply_typmod`: a value that does not fit the declared precision reports `22003` with the magnitude the field admits, `10^(precision - scale)`, or `1` when the precision equals the scale.
#[must_use]
pub fn numeric_field_overflow(precision: u32, scale: i32) -> SQLError {
    let maxdigits = i64::from(precision) - i64::from(scale);
    SQLError::Diagnostic {
        sqlstate: "22003".into(),
        message: "numeric field overflow".into(),
        detail: Some(format!(
            "A field with precision {precision}, scale {scale} must round to an absolute value less than {}.",
            if maxdigits == 0 {
                "1".to_string()
            } else {
                format!("10^{maxdigits}")
            }
        )),
        hint: None,
    }
}
