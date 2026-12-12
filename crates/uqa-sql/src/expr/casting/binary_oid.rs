//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! OID-family and binary representation conversion.

use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

use crate::error::{Result, SQLError};
use crate::expr::{integer_width_for_type, IntegerWidth};

use super::{canonical_cast_source_with_control, out_of_range, text_value, undefined_cast};

/// OID-family values and signed int4 share a binary cast; converting their runtime i64 carrier must preserve those 32 bits.
pub(super) fn cast_integer_from(
    value: &Value,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    control.check()?;
    let source = source_ty
        .map(str::trim)
        .map(|source| source.strip_prefix("pg_catalog.").unwrap_or(source));
    if source == Some("\"char\"") {
        let byte = crate::expr::internal_char::value_byte(value)
            .ok_or_else(|| SQLError::Internal("invalid internal char carrier".into()))?;
        return Ok(Value::Int(i64::from(byte as i8)));
    }
    if matches!(
        source,
        Some(
            "oid"
                | "regclass"
                | "regcollation"
                | "regconfig"
                | "regdictionary"
                | "regnamespace"
                | "regoper"
                | "regoperator"
                | "regproc"
                | "regprocedure"
                | "regrole"
                | "regtype"
        )
    ) {
        if let Value::Int(value) = value {
            let bits = u32::try_from(*value).map_err(|_| out_of_range("oid"))?;
            return Ok(Value::Int(i64::from(i32::from_ne_bytes(
                bits.to_ne_bytes(),
            ))));
        }
    }
    super::cast_integer(value, "integer", control)
}

impl IntegerWidth {
    /// `PostgreSQL` sign-extends int2 to int4, preserves int4's bits and range-checks int8.
    pub(crate) fn cast_to_oid(self, value: i64) -> Result<u32> {
        match self {
            Self::SmallInt => i16::try_from(value)
                .map(|number| i32::from(number).cast_unsigned())
                .map_err(|_| out_of_range("smallint")),
            Self::Integer => i32::try_from(value)
                .map(i32::cast_unsigned)
                .map_err(|_| out_of_range("integer")),
            Self::BigInt => u32::try_from(value).map_err(|_| SQLError::Routine {
                sqlstate: "22003".into(),
                message: "OID out of range".into(),
            }),
        }
    }
}

pub(super) fn cast_oid(
    value: &Value,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    let source = canonical_cast_source_with_control(source_ty, value, control)?;
    if let (Value::Int(value), Some(width)) = (value, integer_width_for_type(&source)) {
        return width
            .cast_to_oid(*value)
            .map(|oid| Value::Int(i64::from(oid)));
    }
    match (source.as_str(), value) {
        (
            "unknown" | "text" | "varchar" | "bpchar" | "name",
            Value::Str(text) | Value::FixedChar(text),
        ) => parse_uint32_input(text, "oid", control),
        (
            "oid" | "regclass" | "regcollation" | "regconfig" | "regdictionary" | "regnamespace"
            | "regoper" | "regoperator" | "regproc" | "regprocedure" | "regrole" | "regtype",
            Value::Int(value),
        ) => u32::try_from(*value)
            .map(|value| Value::Int(i64::from(value)))
            .map_err(|_| out_of_range("oid")),
        _ => Err(undefined_cast(&source, "oid")),
    }
}

pub(super) fn cast_named_oid(
    value: &Value,
    target: &str,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let source = canonical_cast_source_with_control(source_ty, value, control)?;
    match (source.as_str(), value) {
        (source, Value::Str(text) | Value::FixedChar(text))
            if source == target
                || matches!(source, "unknown" | "text" | "varchar" | "bpchar" | "name") =>
        {
            text_value(control.copy_text(text)?, false, control)
        }
        (_, Value::Int(_)) => Ok(control.finish(
            cast_oid(value, source_ty, control)?,
            control.empty_reservation(),
        )?),
        _ => Err(undefined_cast(&source, target)),
    }
}

pub(super) fn invalid_identifier_input(text: &str, target: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!("invalid input syntax for type {target}: \"{text}\""),
    }
}

pub(super) fn accepts_identifier_input(source: &str) -> bool {
    crate::ast::ExpressionPseudoType::from_name(source)
        == Some(crate::ast::ExpressionPseudoType::Unknown)
        || crate::catalog::type_metadata::builtin_scalar_type_by_name(source)
            .is_some_and(crate::type_resolution::is_string_io_type)
}

pub(super) fn cast_unsigned_identifier(
    value: &Value,
    source_ty: Option<&str>,
    target: crate::catalog::operators::OperandType,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    let source = canonical_cast_source_with_control(source_ty, value, control)?;
    let declared = crate::catalog::type_metadata::builtin_scalar_type_by_name(&source);
    match value {
        Value::Str(text) | Value::FixedChar(text) if accepts_identifier_input(&source) => {
            parse_uint32_input(text, target.catalog_name(), control)
        }
        Value::Int(value)
            if declared.is_some_and(|ty| {
                crate::catalog::type_metadata::pg_type_oid(ty) == target as i64
            }) =>
        {
            u32::try_from(*value)
                .map(|value| Value::Int(i64::from(value)))
                .map_err(|_| out_of_range(target.catalog_name()))
        }
        _ => Err(undefined_cast(
            super::postgres_type_display_name(&source),
            target.catalog_name(),
        )),
    }
}

pub(super) fn cast_bytea(
    value: &Value,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let source = canonical_cast_source_with_control(source_ty, value, control)?;
    match (source.as_str(), value) {
        (source, Value::Bytes(_))
            if matches!(
                crate::catalog::type_metadata::builtin_scalar_type_by_name(source),
                Some(crate::ColumnType::Bytea | crate::ColumnType::Statistics(_))
            ) =>
        {
            Ok(control.copy_value(value)?)
        }
        ("int2" | "int4" | "int8", Value::Int(value)) => {
            integer_to_bytea(*value, Some(&source), control)
        }
        (
            "unknown" | "text" | "varchar" | "bpchar" | "name",
            Value::Str(text) | Value::FixedChar(text),
        ) => parse_bytea_input(text, control),
        _ => Err(undefined_cast(&source, "bytea")),
    }
}

/// Read the text input of a `bytea` value as `byteain` does: the hex format after `\\x`, otherwise the escape format.
fn parse_bytea_input(text: &str, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let bytes = match text.strip_prefix("\\x") {
        Some(hex) => crate::expr::encoding::hex_decode_with_control(hex, control)?,
        None => crate::expr::encoding::escape_decode_with_control(text, control)?,
    };
    finish_bytes(bytes, control)
}

/// `uint32in_subr`: the text is read as `strtoul` with base 0 reads it, so surrounding whitespace is ignored, a `0x` prefix selects hexadecimal digits and a leading `0` octal ones; digits the base rejects report `22P02` and a value past `uint32` reports `22003`.
fn parse_uint32_input(text: &str, target: &str, control: &ProductionControl<'_>) -> Result<Value> {
    for _ in text.as_bytes().chunks(4096) {
        control.check()?;
    }
    use crate::expr::integer_input::{parse_uint32, IntegerInputError};
    parse_uint32(text)
        .map(|value| Value::Int(i64::from(value)))
        .map_err(|error| match error {
            IntegerInputError::InvalidSyntax => invalid_identifier_input(text, target),
            IntegerInputError::OutOfRange => SQLError::Routine {
                sqlstate: "22003".into(),
                message: format!("value \"{text}\" is out of range for type {target}"),
            },
        })
}

fn integer_to_bytea(
    value: i64,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (source, _) =
        crate::ast::split_type_modifier_with_control(source_ty.unwrap_or("integer"), control)?;
    let bytes = value.to_be_bytes();
    let slice = match &**source {
        "smallint" | "int2" | "pg_catalog.int2" => {
            i16::try_from(value).map_err(|_| out_of_range("smallint"))?;
            &bytes[6..]
        }
        "bigint" | "int8" | "bigserial" | "serial8" | "pg_catalog.int8" => &bytes[..],
        "integer" | "int" | "int4" | "serial" | "serial4" | "pg_catalog.int4" => {
            i32::try_from(value).map_err(|_| out_of_range("integer"))?;
            &bytes[4..]
        }
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast {other} to bytea"
            )))
        }
    };
    let mut output = ProductionVec::new(*control);
    output.reserve(slice.len())?;
    for byte in slice {
        output.push_copy(*byte)?;
    }
    finish_bytes(output.finish()?, control)
}

fn finish_bytes(
    bytes: Produced<Vec<u8>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (bytes, memory) = bytes.into_parts();
    Ok(control.finish(Value::Bytes(bytes), memory)?)
}

pub(super) fn bytea_to_integer(bytes: &[u8], target: &str) -> Result<i64> {
    let width = match target {
        "smallint" => 2,
        "integer" => 4,
        _ => 8,
    };
    if bytes.len() > width {
        return Err(out_of_range(target));
    }
    let mut extended = [0_u8; 8];
    let offset = width - bytes.len();
    extended[8 - width + offset..].copy_from_slice(bytes);
    Ok(match width {
        2 => i64::from(i16::from_be_bytes([extended[6], extended[7]])),
        4 => i64::from(i32::from_be_bytes([
            extended[4],
            extended[5],
            extended[6],
            extended[7],
        ])),
        _ => i64::from_be_bytes(extended),
    })
}
