//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL cast dispatch and scalar, numeric, and range conversion.

mod array;
mod binary_oid;
mod bit_string;
pub(super) mod inet;
use super::scalar_geospatial as point;
use crate::ExpressionTypeName as _;
mod legacy_vector;
pub(crate) mod numeric;
pub(crate) mod resolved;
mod temporal;
pub(super) use temporal::round_temporal_precision;

use super::conversion::value_to_string_with_control;
use super::{out_of_range, ArrayValue, IntegerWidth, Result, SQLError, TemporalValue, Value};
use crate::ast::RangeSubtype;
use uqa_core::memory::{Produced, ProductionControl, ProductionString, ProductionVec};

/// Cast a value to the named SQL type, mirroring `CAST(expr AS ty)`.
/// Types outside the engine's coercion surface return
/// [`SQLError::Unsupported`].
pub fn cast_value(v: &Value, ty: &str) -> Result<Value> {
    cast_value_from(v, ty, None)
}

/// Cast a value while preserving an explicitly declared source type when the runtime carrier erases it. `PostgreSQL` 18 integer-to-`bytea`/`oid` casts and `xid` cast rejection require the source's declared identity.
pub fn cast_value_from(v: &Value, ty: &str, source_ty: Option<&str>) -> Result<Value> {
    cast_value_from_with_control(v, ty, source_ty, &ProductionControl::uncontrolled())?
        .into_uncontrolled()
        .map_err(|_| SQLError::Internal("ordinary cast production owner".into()))
}

#[expect(
    clippy::too_many_lines,
    reason = "cast matrix preserves source-target and error precedence"
)]
pub fn cast_value_from_with_control(
    v: &Value,
    ty: &str,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if let Value::Datum(datum) = v {
        return cast_value_from_with_control(
            &*super::datums::read_with_control(datum, control)?,
            ty,
            source_ty,
            control,
        );
    }
    let canonical = canonical_cast_spelling(ty, control)?;
    let ty = canonical.as_ref().map_or(ty, |name| name.as_str());
    if let Some(pseudo) = crate::ast::ExpressionPseudoType::from_name(ty) {
        let source = canonical_cast_source_with_control(source_ty, v, control)?;
        let source = crate::ColumnType::from_expression_type_name_with_control(&source, control)?;
        return crate::type_resolution::pseudo_cast::cast_value(
            &crate::ColumnType::Pseudo(pseudo),
            Some(&source),
            v,
            control,
        );
    }
    if matches!(v, Value::Null) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    let canonical_source = source_ty
        .map(|name| canonical_cast_spelling(name, control))
        .transpose()?
        .flatten();
    let source_ty = canonical_source
        .as_deref()
        .map(String::as_str)
        .or(source_ty);
    let (base, modifier) = crate::ast::split_type_modifier_with_control(ty, control)?;
    let target = base
        .trim()
        .strip_prefix("pg_catalog.")
        .unwrap_or(base.trim());
    if let Some(target @ (crate::ColumnType::PgNodeTree | crate::ColumnType::Statistics(_))) =
        crate::catalog::type_metadata::builtin_scalar_type_by_name(target)
    {
        let source = canonical_cast_source_with_control(source_ty, v, control)?;
        if crate::catalog::type_metadata::builtin_scalar_type_by_name(&source) == Some(target) {
            return Ok(control.copy_value(v)?);
        }
        let name =
            crate::catalog::type_metadata::builtin_type_name(target).expect("catalog input type");
        return match source.as_str() {
            "unknown" | "text" | "varchar" | "bpchar" | "name" => Err(SQLError::Unsupported(
                format!("cannot accept a value of type {name}"),
            )),
            _ => Err(undefined_cast(postgres_type_display_name(&source), name)),
        };
    }
    if matches!(target, "bit" | "\"bit\"" | "varbit" | "bit varying") {
        let target = crate::ColumnType::from_sql_name_with_control(ty, control)?;
        return bit_string::cast(v, &target, source_ty, control);
    }
    if matches!(target, "vector" | "tensor") {
        return match &*crate::ColumnType::from_sql_name_with_control(ty, control)? {
            crate::ColumnType::Vector(dimensions) => {
                crate::assignment::conversion::convert_vector_with_control(v, *dimensions, control)
            }
            crate::ColumnType::Tensor(dimensions) => {
                crate::assignment::conversion::convert_tensor_with_control(v, *dimensions, control)
            }
            _ => Err(SQLError::Internal(
                "resolved dense cast has no dimension".into(),
            )),
        };
    }
    if let Value::BitString(value) = v {
        let integer_target = match target {
            "integer" | "int" | "int4" => Some("integer"),
            "bigint" | "int8" => Some("bigint"),
            "smallint" | "int2" => Some("smallint"),
            _ => None,
        };
        if let Some(target) = integer_target {
            return Ok(control.finish(
                bit_string::integer(value, target, source_ty, control)?,
                control.empty_reservation(),
            )?);
        }
    }
    if matches!(v, Value::Void)
        && !matches!(
            target,
            "void"
                | "text"
                | "name"
                | "varchar"
                | "character varying"
                | "bpchar"
                | "character"
                | "char"
        )
    {
        return Err(undefined_cast("void", postgres_type_display_name(target)));
    }
    if let Some(element_type) = array_scalar_type_name(ty) {
        let source_element_type = source_ty.and_then(array_scalar_type_name).or(match v {
            Value::LegacyVector(vector) => Some(match vector.kind() {
                uqa_core::LegacyVectorKind::SmallInteger => "smallint",
                uqa_core::LegacyVectorKind::Oid => "oid",
            }),
            _ => None,
        });
        let array = if let Value::Str(text) = v {
            array::parse_pg_array_literal_with_input(
                text,
                char::from(crate::catalog::type_metadata::DEFAULT_TYPE_DELIMITER),
                control,
                |value| {
                    cast_value_from_with_control(&value, element_type, source_element_type, control)
                },
            )?
        } else {
            let array = match v {
                Value::Array(array) => array,
                Value::LegacyVector(vector) => vector.as_array(),
                other => {
                    return Err(SQLError::TypeMismatch(format!(
                        "CAST AS {ty}: expected array, got {other:?}"
                    )));
                }
            };
            let elements = array::cast_array_elements(
                array.elements(),
                element_type,
                source_element_type,
                control,
            )?;
            let normalize_empty = array.elements().is_empty()
                && !array::binary_compatible_elements(source_element_type, element_type, control)?;
            let mut bounds = ProductionVec::new(*control);
            bounds.reserve(array.lower_bounds().len())?;
            if !normalize_empty {
                for lower in array.lower_bounds() {
                    bounds.push_copy(*lower)?;
                }
            }
            ArrayValue::with_lower_bounds_with_control(elements, bounds.finish()?, control)?
                .ok_or_else(|| {
                    SQLError::TypeMismatch("array dimensions changed during cast".into())
                })?
        };
        let (array, memory) = array.into_parts();
        let element = crate::ColumnType::from_sql_name_with_control(element_type, control)?;
        let oid = crate::catalog::type_metadata::pg_type_oid(&element) as u32;
        return Ok(control.finish(Value::Array(array.with_element_type_oid(Some(oid))), memory)?);
    }
    use crate::catalog::type_metadata::builtin_scalar_type_by_name;
    use crate::ColumnType;
    if let Some(target @ (ColumnType::TupleIdentifier | ColumnType::LogSequenceNumber)) =
        builtin_scalar_type_by_name(&base)
    {
        let source = canonical_cast_source_with_control(source_ty, v, control)?;
        if builtin_scalar_type_by_name(&source) == Some(target)
            && matches!(
                (v, target),
                (Value::TupleIdentifier(_), ColumnType::TupleIdentifier)
                    | (Value::LogSequenceNumber(_), ColumnType::LogSequenceNumber)
            )
        {
            return Ok(control.copy_value(v)?);
        }
        if let Value::Str(text) | Value::FixedChar(text) = v {
            if binary_oid::accepts_identifier_input(&source) {
                let value = match target {
                    ColumnType::TupleIdentifier => {
                        Value::TupleIdentifier(super::tuple_identifier::input(text, control)?)
                    }
                    ColumnType::LogSequenceNumber => Value::LogSequenceNumber(
                        uqa_core::LogSequenceNumber::parse(text)
                            .ok_or_else(|| binary_oid::invalid_identifier_input(text, &base))?,
                    ),
                    _ => unreachable!(),
                };
                return Ok(control.finish(value, control.empty_reservation())?);
            }
        }
        return Err(undefined_cast(postgres_type_display_name(&source), &base));
    }
    let value = match &**base {
        "void" | "pg_catalog.void" => {
            let source = canonical_cast_source_with_control(source_ty, v, control)?;
            if matches!(
                source.as_str(),
                "unknown" | "text" | "name" | "varchar" | "bpchar" | "void"
            ) {
                Ok(Value::Void)
            } else {
                Err(undefined_cast(postgres_type_display_name(&source), "void"))
            }
        }
        "smallint" | "int2" | "pg_catalog.int2" => cast_integer(v, IntegerWidth::SmallInt, control),
        "integer" | "int" | "int4" | "serial" | "serial4" | "pg_catalog.int4" => {
            binary_oid::cast_integer_from(v, source_ty, control)
        }
        "bigint" | "int8" | "bigserial" | "serial8" | "pg_catalog.int8" => {
            cast_integer(v, IntegerWidth::BigInt, control)
        }
        "real" | "float4" | "pg_catalog.float4" => {
            super::floating::to_float_with_control(v, super::FloatWidth::Real, control)
                .map(Value::Float)
        }
        "float8" | "double" | "double precision" | "pg_catalog.float8" => {
            super::floating::to_float_with_control(v, super::FloatWidth::DoublePrecision, control)
                .map(Value::Float)
        }
        "numeric" | "decimal" => {
            let modifier = if let Some(modifier) = modifier {
                let mut parts = modifier.split(',').map(str::trim);
                let precision: u32 = parts
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or_else(|| SQLError::TypeMismatch("bad numeric precision".into()))?;
                let scale: i32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                Some((precision, scale))
            } else {
                None
            };
            if let (Value::Float(_), Some(name)) = (v, source_ty) {
                let ty = crate::ColumnType::from_sql_name_with_control(name, control)?;
                let (precision, scale) = modifier.unzip();
                if let Some(cast) = numeric::NumericCast::select(
                    &ty,
                    &crate::ColumnType::Numeric { precision, scale },
                ) {
                    return cast.evaluate(v, control);
                }
            }
            return numeric::finish(
                super::conversion::to_decimal_with_control(v, control)?,
                modifier,
                control,
            );
        }
        "regoper" | "regoperator" | "regproc" | "regprocedure" | "regrole" | "regtype"
            if matches!(v, Value::Int(_)) =>
        {
            cast_oid(v, source_ty, control)
        }
        "text"
        | "refcursor"
        | "pg_catalog.refcursor"
        | "name"
        | "regproc"
        | "regprocedure"
        | "regoper"
        | "regoperator"
        | "regtype"
        | "aclitem" => {
            let source = source_ty
                .map(str::trim)
                .map(|source| source.strip_prefix("pg_catalog.").unwrap_or(source));
            if target == "name" && source != Some("\"char\"") {
                let prefix = match v {
                    Value::Str(text) => Some(crate::catalog::name::prefix(text, 0)),
                    Value::FixedChar(text) => {
                        Some(crate::catalog::name::prefix(text, 0).trim_end_matches(' '))
                    }
                    _ => None,
                };
                if let Some(prefix) = prefix {
                    return text_value(control.copy_text(prefix)?, false, control);
                }
            }
            let text = match (source, v) {
                (Some("int2vector" | "oidvector"), _) => {
                    match super::conversion::vector_value_to_string_with_control(v, control)? {
                        Some(text) => text,
                        None => value_to_string_with_control(v, control)?,
                    }
                }
                (
                    Some(
                        "regoper" | "regoperator" | "regproc" | "regprocedure" | "regclass"
                        | "regcollation" | "regconfig" | "regdictionary" | "regnamespace"
                        | "regrole" | "regtype",
                    ),
                    Value::Int(0),
                ) => control.copy_text("-")?,
                _ => cast_text(v, source_ty, control)?,
            };
            if target == "name" && text.len() > crate::catalog::name::MAX_BYTES {
                return text_value(
                    control.copy_text(crate::catalog::name::prefix(&text, 0))?,
                    false,
                    control,
                );
            }
            return text_value(text, false, control);
        }
        "int2vector" | "pg_catalog.int2vector" => {
            return legacy_vector::cast_int2vector(v, source_ty, control);
        }
        "oidvector" | "pg_catalog.oidvector" => {
            return legacy_vector::cast_oidvector(v, source_ty, control);
        }
        "oid" | "pg_catalog.oid" => cast_oid(v, source_ty, control),
        "regclass"
        | "pg_catalog.regclass"
        | "regnamespace"
        | "pg_catalog.regnamespace"
        | "regcollation"
        | "pg_catalog.regcollation"
        | "regconfig"
        | "pg_catalog.regconfig"
        | "regdictionary"
        | "pg_catalog.regdictionary"
        | "regrole"
        | "pg_catalog.regrole" => return cast_named_oid(v, target, source_ty, control),
        "xid" | "pg_catalog.xid" => cast_unsigned_identifier(
            v,
            source_ty,
            crate::catalog::operators::OperandType::Xid,
            control,
        ),
        "cid" | "pg_catalog.cid" => cast_unsigned_identifier(
            v,
            source_ty,
            crate::catalog::operators::OperandType::Cid,
            control,
        ),
        "\"char\"" => {
            let source = canonical_cast_source_with_control(source_ty, v, control)?;
            let byte = if source.as_str() == "\"char\"" {
                super::internal_char::value_byte(v)
                    .ok_or_else(|| SQLError::Internal("invalid internal char carrier".into()))?
            } else if let ("int4", Value::Int(value)) = (source.as_str(), v) {
                i8::try_from(*value).map_err(|_| out_of_range("\"char\""))? as u8
            } else {
                let text = value_to_string_with_control(v, control)?;
                super::internal_char::input_byte(&text)
            };
            return Ok(super::internal_char::carrier_with_control(byte, control)?);
        }
        "uuid" => return cast_uuid(v, control),
        "inet" => return inet::cast(v, control),
        "point" => return point::cast(v, control),
        "jsonpath" => return super::json::cast_path(v, control),
        // Every row is a record; `record_in` cannot read text without a composite type to read it as.
        "record" => {
            return match v {
                Value::Row(_) | Value::Record(_) => Ok(control.copy_value(v)?),
                Value::Str(_) | Value::FixedChar(_) => Err(SQLError::Routine {
                    sqlstate: "0A000".into(),
                    message: "input of anonymous composite types is not implemented".into(),
                }),
                _ => Err(undefined_cast(
                    &canonical_cast_source_with_control(source_ty, v, control)?,
                    "record",
                )),
            };
        }
        "varchar" | "character varying" => {
            let text = cast_text(v, source_ty, control)?;
            let Some(modifier) = modifier else {
                return text_value(text, false, control);
            };
            let limit: usize = modifier
                .trim()
                .parse()
                .map_err(|_| SQLError::TypeMismatch(format!("bad length modifier {modifier}")))?;
            return character_value(text, limit, false, control);
        }
        "bpchar" if modifier.is_none() => {
            let text = match v {
                // A relabel to the same unlimited type keeps its padding;
                // conversion through text would trim significant enum input.
                Value::FixedChar(text) => control.copy_text(text)?,
                _ => cast_text(v, source_ty, control)?,
            };
            return text_value(text, true, control);
        }
        "character" | "char" | "bpchar" => {
            let text = cast_text(v, source_ty, control)?;
            let limit: usize = match modifier {
                Some(modifier) => modifier.trim().parse().map_err(|_| {
                    SQLError::TypeMismatch(format!("bad length modifier {modifier}"))
                })?,
                None => 1,
            };
            if limit == 0 {
                return Err(SQLError::TypeMismatch(
                    "CHARACTER length must be greater than zero".into(),
                ));
            }
            return character_value(text, limit, true, control);
        }
        "date" => cast_temporal(v, source_ty, TemporalCastTarget::Date, None, control),
        "time" | "time without time zone" => {
            cast_temporal(v, source_ty, TemporalCastTarget::Time, modifier, control)
        }
        "timetz" | "time with time zone" => {
            cast_temporal(v, source_ty, TemporalCastTarget::TimeTz, modifier, control)
        }
        "timestamp" | "datetime" | "timestamp without time zone" => cast_temporal(
            v,
            source_ty,
            TemporalCastTarget::Timestamp,
            modifier,
            control,
        ),
        "timestamptz" | "timestamp with time zone" => cast_temporal(
            v,
            source_ty,
            TemporalCastTarget::TimestampTz,
            modifier,
            control,
        ),
        "interval" => temporal::cast_interval(v, source_ty, ty, control),
        name if name.starts_with("interval ") => temporal::cast_interval(v, source_ty, ty, control),
        "int4range" => return cast_range(v, source_ty, RangeSubtype::Integer, control),
        "int8range" => return cast_range(v, source_ty, RangeSubtype::BigInteger, control),
        "numrange" => return cast_range(v, source_ty, RangeSubtype::Numeric, control),
        "daterange" => return cast_range(v, source_ty, RangeSubtype::Date, control),
        "tsrange" => return cast_range(v, source_ty, RangeSubtype::Timestamp, control),
        "tstzrange" => return cast_range(v, source_ty, RangeSubtype::TimestampTz, control),
        "int4multirange" => return cast_multirange(v, source_ty, RangeSubtype::Integer, control),
        "int8multirange" => {
            return cast_multirange(v, source_ty, RangeSubtype::BigInteger, control);
        }
        "nummultirange" => return cast_multirange(v, source_ty, RangeSubtype::Numeric, control),
        "datemultirange" => return cast_multirange(v, source_ty, RangeSubtype::Date, control),
        "tsmultirange" => return cast_multirange(v, source_ty, RangeSubtype::Timestamp, control),
        "tstzmultirange" => {
            return cast_multirange(v, source_ty, RangeSubtype::TimestampTz, control);
        }
        "json" => return super::json::cast_json_value_with_control(v, false, control),
        "xml" => {
            return cast_xml(
                v,
                source_ty,
                crate::xml::XMLOption::Content,
                control,
                |_| {},
            )
        }
        "tsvector" => {
            let (Value::Str(input) | Value::FixedChar(input)) = v else {
                return Err(SQLError::TypeMismatch(
                    "tsvector input requires text".into(),
                ));
            };
            return crate::tsvector::canonical_text(input, control);
        }
        "tsquery" => {
            let source =
                source_ty.and_then(crate::catalog::type_metadata::builtin_scalar_type_by_name);
            return crate::tsvector::query::cast(v, source, control, |_| {});
        }
        "jsonb" => return super::json::cast_json_value_with_control(v, true, control),
        "bytea" => return cast_bytea(v, source_ty, control),
        "boolean" | "bool" => cast_boolean(v),
        other => Err(SQLError::Unsupported(format!("CAST AS {other}"))),
    }?;
    Ok(control.finish(value, control.empty_reservation())?)
}

/// Resolve catalog identifiers and array declarations at the cast boundary, before passing their physical SQL spelling to the conversion.
fn canonical_cast_spelling(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<String>>> {
    let name = name.trim();
    if name.starts_with('_')
        || name.contains('"')
        || name.ends_with("[]")
        || name
            .split_once('.')
            .is_some_and(|(schema, _)| schema.eq_ignore_ascii_case("pg_catalog"))
    {
        let ty = crate::ColumnType::from_expression_type_name_with_control(name, control)?;
        return Ok(Some(ty.sql_name_with_control(control)?));
    }
    Ok(None)
}

/// Each scalar leaf has the same input type across all declared array dimensions.
fn array_scalar_type_name(ty: &str) -> Option<&str> {
    let mut element = ty.trim().strip_suffix("[]")?.trim_end();
    while let Some(inner) = element.strip_suffix("[]") {
        element = inner.trim_end();
    }
    Some(element)
}

pub(super) fn cast_xml(
    value: &Value,
    source: Option<&str>,
    option: crate::xml::XMLOption,
    control: &ProductionControl<'_>,
    notice: impl FnMut(crate::SQLNotice),
) -> Result<Produced<Value>> {
    control.check()?;
    if matches!(value, Value::Null) {
        return Ok(control.copy_value(value)?);
    }
    let declared = source
        .filter(|source| *source != "unknown")
        .map(|source| crate::ColumnType::from_sql_name_with_control(source, control))
        .transpose()?;
    if declared.as_deref() == Some(&crate::ColumnType::XML) {
        return Ok(control.copy_value(value)?);
    }
    let source = declared
        .as_deref()
        .map(|ty| ty.sql_name_with_control(control))
        .transpose()?;
    let source =
        canonical_cast_source_with_control(source.as_deref().map(String::as_str), value, control)?;
    if !matches!(
        source.as_str(),
        "unknown" | "text" | "varchar" | "bpchar" | "name"
    ) {
        return Err(undefined_cast(postgres_type_display_name(&source), "xml"));
    }
    parse_xml(value, Some(&source), option, control, notice)
}

/// SQL/XML converts its argument to text before applying the selected document mode.
pub(super) fn parse_xml(
    value: &Value,
    source: Option<&str>,
    option: crate::xml::XMLOption,
    control: &ProductionControl<'_>,
    notice: impl FnMut(crate::SQLNotice),
) -> Result<Produced<Value>> {
    if matches!(value, Value::Null) {
        return Ok(control.copy_value(value)?);
    }
    let text = cast_text(value, source, control)?;
    crate::xml::validate_with_control(&text, option, control, notice)?;
    text_value(text, false, control)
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
    text: Produced<String>,
    limit: usize,
    fixed: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let mut count = 0;
    let mut end = 0;
    for (index, character) in text.char_indices().take(limit) {
        control.check()?;
        count += 1;
        end = index + character.len_utf8();
    }
    let mut output = ProductionString::from_produced(text, *control)?;
    output.truncate(end)?;
    if fixed {
        for _ in count..limit {
            output.push(' ')?;
        }
    }
    text_value(output.finish()?, fixed, control)
}

fn cast_range(
    v: &Value,
    source_ty: Option<&str>,
    subtype: RangeSubtype,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let source = source_ty
        .map(|source| canonical_type_name(source, control))
        .transpose()?;
    let source = source.as_ref().map(|source| source.as_str());
    if source.is_some_and(|source| {
        source != subtype.range_name() && !matches!(source, "unknown" | "cstring")
    }) {
        return Err(undefined_cast(
            source.unwrap_or("unknown"),
            subtype.range_name(),
        ));
    }
    let (Value::Str(text) | Value::FixedChar(text)) = v else {
        return Err(undefined_cast(
            source.unwrap_or("unknown"),
            subtype.range_name(),
        ));
    };
    text_value(
        super::range::canonical_range_text_with_control(text, subtype, control)?,
        false,
        control,
    )
}

fn cast_multirange(
    v: &Value,
    source_ty: Option<&str>,
    subtype: RangeSubtype,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let source = source_ty
        .map(|source| canonical_type_name(source, control))
        .transpose()?;
    let source = source.as_ref().map(|source| source.as_str());
    let (Value::Str(text) | Value::FixedChar(text)) = v else {
        return Err(undefined_cast(
            source.unwrap_or("unknown"),
            subtype.multirange_name(),
        ));
    };
    let text = match source {
        Some(source) if source == subtype.range_name() => {
            super::range::canonical_range_as_multirange_text_with_control(text, subtype, control)?
        }
        None | Some("unknown" | "cstring") => {
            super::range::canonical_multirange_text_with_control(text, subtype, control)?
        }
        Some(source) if source == subtype.multirange_name() => {
            super::range::canonical_multirange_text_with_control(text, subtype, control)?
        }
        Some(source) => return Err(undefined_cast(source, subtype.multirange_name())),
    };
    text_value(text, false, control)
}

fn canonical_type_name(
    type_name: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let mut normalized = ProductionString::new(*control);
    for character in type_name.trim().chars() {
        normalized.push(character.to_ascii_lowercase())?;
    }
    Ok(control.copy_text(
        normalized
            .strip_prefix("pg_catalog.")
            .unwrap_or(&normalized),
    )?)
}

/// Apply `PostgreSQL` prefix `-` while retaining the operand's declared type.
pub fn negate_value(value: &Value, source_ty: Option<&str>) -> Result<Value> {
    negate_value_with_control(value, source_ty, &ProductionControl::uncontrolled())?
        .into_uncontrolled()
        .map_err(|_| SQLError::Internal("ordinary negation owner".into()))
}

pub fn negate_value_with_control(
    value: &Value,
    source_ty: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if matches!(value, Value::Null) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    let source = canonical_cast_source_with_control(source_ty, value, control)?;
    negate_canonical_value(value, &source, control)
}

pub(crate) fn negate_canonical_value(
    value: &Value,
    source: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let result = match (source, value) {
        (_, Value::Null) => Ok(Value::Null),
        ("int2", Value::Int(value)) => i16::try_from(*value)
            .ok()
            .and_then(i16::checked_neg)
            .map(|value| Value::Int(i64::from(value)))
            .ok_or_else(|| out_of_range("smallint")),
        ("int4", Value::Int(value)) => i32::try_from(*value)
            .ok()
            .and_then(i32::checked_neg)
            .map(|value| Value::Int(i64::from(value)))
            .ok_or_else(|| out_of_range("integer")),
        ("int8", Value::Int(value)) => value
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| out_of_range("bigint")),
        ("float4" | "float8", Value::Float(value)) => Ok(Value::Float(-value)),
        ("numeric", Value::Decimal(value)) => {
            let (value, memory) = value.negated_with_control(control)?.into_parts();
            return Ok(control.finish(Value::Decimal(value), memory)?);
        }
        ("interval", Value::Temporal(interval @ TemporalValue::Interval { .. })) => {
            Ok(Value::Temporal(
                super::IntervalFields::of(interval)
                    .expect("interval operand")
                    .negate()?
                    .value(),
            ))
        }
        _ => Err(crate::type_resolution::undefined_prefix_operator(
            "-",
            postgres_type_display_name(source),
        )),
    }?;
    Ok(control.finish(result, control.empty_reservation())?)
}

fn canonical_cast_source_with_control(
    source_ty: Option<&str>,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let source = source_ty.unwrap_or(match value {
        Value::Str(_) | Value::FixedChar(_) => "unknown",
        Value::Int(_) => "integer",
        Value::Bool(_) => "boolean",
        Value::Float(_) => "double precision",
        Value::Decimal(_) => "numeric",
        Value::Bytes(_) => "bytea",
        Value::BitString(_) => "bit",
        Value::TupleIdentifier(_) => crate::catalog::operators::OperandType::Tid.catalog_name(),
        Value::LogSequenceNumber(_) => {
            crate::catalog::operators::OperandType::LogSequenceNumber.catalog_name()
        }
        Value::Temporal(TemporalValue::Date { .. }) => "date",
        Value::Temporal(TemporalValue::Time { .. }) => "time without time zone",
        Value::Temporal(TemporalValue::TimeTz { .. }) => "time with time zone",
        Value::Temporal(TemporalValue::Timestamp { .. }) => "timestamp without time zone",
        Value::Temporal(TemporalValue::TimestampTz { .. }) => "timestamp with time zone",
        Value::Temporal(TemporalValue::Interval { .. }) => "interval",
        Value::Json(_) => "json",
        Value::JsonB(_) => "jsonb",
        Value::Array(_) => "anyarray",
        Value::Extension(_) | Value::Enum(_) => super::value_type_name(value),
        Value::Datum(value) => super::datums::type_name(value),
        Value::LegacyVector(vector) => vector.kind().type_name(),
        Value::List(_) => "anyarray",
        Value::Row(_) | Value::Record(_) => "record",
        Value::Map(_) => "jsonb",
        Value::Null => "unknown",
        Value::Void => "void",
    });
    let declared = canonical_cast_spelling(source, control)?;
    let source = declared.as_ref().map_or(source, |name| name.as_str());
    let (source, _) = crate::ast::split_type_modifier_with_control(source, control)?;
    let mut normalized = ProductionString::new(*control);
    for (index, word) in source.split_whitespace().enumerate() {
        if index != 0 {
            normalized.push(' ')?;
        }
        for character in word.chars() {
            normalized.push(character.to_ascii_lowercase())?;
        }
    }
    let source = normalized
        .strip_prefix("pg_catalog.")
        .unwrap_or(&normalized);
    let canonical = match source {
        "smallint" | "int2" => "int2",
        "integer" | "int" | "int4" | "serial" | "serial4" => "int4",
        "bigint" | "int8" | "bigserial" | "serial8" => "int8",
        "character varying" | "varchar" => "varchar",
        "character" | "char" | "bpchar" => "bpchar",
        "\"bit\"" | "bit" => "bit",
        "bit varying" | "varbit" => "varbit",
        "boolean" | "bool" => "bool",
        "double" | "double precision" | "float8" => "float8",
        "real" | "float4" => "float4",
        other => other,
    };
    Ok(control.copy_text(canonical)?)
}

fn undefined_cast(source: &str, target: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42846".into(),
        message: format!("cannot cast type {source} to {target}"),
    }
}

fn postgres_type_display_name(name: &str) -> &str {
    match name {
        "int2" => "smallint",
        "int4" => "integer",
        "int8" => "bigint",
        "float4" => "real",
        "float8" => "double precision",
        "bool" => "boolean",
        "varchar" => "character varying",
        "bpchar" => "character",
        other => other,
    }
}

fn cast_text(
    value: &Value,
    source: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    if source == Some("\"char\"") {
        return cast_text_from_type(value, Some(&crate::ColumnType::InternalChar), control);
    }
    if let (Value::Float(_) | Value::Array(_) | Value::Str(_) | Value::Bytes(_), Some(source)) =
        (value, source)
    {
        let source = crate::ast::ColumnType::from_sql_name_with_control(source, control);
        match source {
            Ok(source) => return cast_text_from_type(value, Some(&source), control),
            Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
            _ => {}
        }
    }
    cast_text_from_type(value, None, control)
}

fn cast_text_from_type(
    value: &Value,
    source: Option<&crate::ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    if matches!(source, Some(crate::ColumnType::Point)) {
        return point::output(value, control);
    }
    if matches!(source, Some(crate::ColumnType::Inet)) {
        return inet::text(value, control);
    }
    if matches!(source, Some(crate::ColumnType::InternalChar)) {
        let byte = super::internal_char::value_byte(value)
            .ok_or_else(|| SQLError::Internal("invalid internal char carrier".into()))?;
        return Ok(super::internal_char::output_with_control(byte, control)?);
    }
    if let (Value::Float(value), Some(crate::ColumnType::Real)) = (value, source) {
        return super::floating::format_real_with_control(*value as f32, control);
    }
    if let Some(crate::ColumnType::Statistics(kind)) = source {
        return crate::catalog::statistics::data::output(*kind, value, control);
    }
    if let (Value::Array(_), Some(source @ crate::ColumnType::Array(_))) = (value, source) {
        return crate::result::format_postgres_text_with_control(value, source, None, control);
    }
    value_to_string_with_control(value, control)
}

fn cast_uuid(value: &Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let text = match value {
        Value::Str(text) | Value::FixedChar(text) => text,
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to uuid"
            )));
        }
    };
    text_value(
        super::uuid::canonicalize_uuid_with_control(text, control)?,
        false,
        control,
    )
}

/// CAST to the integer family with `PostgreSQL` conversion rules:
/// float8 rounds half-to-even, numeric rounds half-away-from-zero,
/// strings must be integral text, and the result must fit the target
/// width.
pub(super) fn cast_integer(
    v: &Value,
    target: IntegerWidth,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    control.check()?;
    let n: i64 = match v {
        Value::Int(n) => *n,
        Value::Bool(b) => i64::from(*b),
        Value::Float(f) => {
            if !f.is_finite() {
                return Err(target.out_of_range());
            }
            let rounded = f.round_ties_even();
            // `i64::MAX as f64` rounds up to 2^63.  Comparing with `>` would
            // therefore admit 2^63 and Rust's float-to-int cast would silently
            // saturate it to `i64::MAX`.
            if rounded < i64::MIN as f64 || rounded >= 9_223_372_036_854_775_808.0 {
                return Err(target.out_of_range());
            }
            rounded as i64
        }
        Value::Decimal(d) => d
            .round_to_scale_with_control(0, control)?
            .ok_or_else(|| target.out_of_range())?
            .to_i64_trunc_with_control(control)?
            .ok_or_else(|| target.out_of_range())?,
        Value::Str(s) | Value::FixedChar(s) => return integer_from_text(s, target).map(Value::Int),
        Value::Bytes(bytes) => bytea_to_integer(bytes, target)?,
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast {other:?} to {}",
                crate::ColumnType::from(target).regtype_name()
            )));
        }
    };
    if !target.contains(n) {
        return Err(target.out_of_range());
    }
    Ok(Value::Int(n))
}

/// `boolin`: `PostgreSQL`'s `parse_bool` over trimmed text, accepting case-insensitive prefixes of `true`, `false`, `yes` and `no`, `on`, at least two letters of `off`, and `1` and `0`.
#[must_use]
pub fn parse_boolean_input(text: &str) -> Option<bool> {
    let text = text.trim();
    let matches_prefix = |word: &str| {
        !text.is_empty()
            && word
                .get(..text.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(text))
    };
    if matches_prefix("true") || matches_prefix("yes") || text == "1" {
        Some(true)
    } else if matches_prefix("false") || matches_prefix("no") || text == "0" {
        Some(false)
    } else if text.eq_ignore_ascii_case("on") {
        Some(true)
    } else if matches_prefix("off") && text.len() >= 2 {
        Some(false)
    } else {
        None
    }
}

/// The error `boolin` reports for text that is not a boolean.
#[must_use]
pub fn invalid_boolean_input(text: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!("invalid input syntax for type boolean: \"{text}\""),
    }
}

/// Text read as `PostgreSQL`'s `int2in`, `int4in` and `int8in` read it, whose out-of-range error names the text and the type.
pub(crate) use uqa_sql_types::expr::integer_from_text;

/// CAST to boolean: strings follow `PostgreSQL`'s `parse_bool`
/// (prefixes of true/false/yes/no, on/off, 1/0); numbers are non-zero
/// tests.
pub(super) fn cast_boolean(v: &Value) -> Result<Value> {
    match v {
        Value::Bool(b) => Ok(Value::Bool(*b)),
        Value::Int(n) => Ok(Value::Bool(*n != 0)),
        Value::Float(f) => Ok(Value::Bool(*f != 0.0)),
        Value::Decimal(d) => Ok(Value::Bool(!d.is_zero())),
        Value::Str(s) | Value::FixedChar(s) => parse_boolean_input(s)
            .map(Value::Bool)
            .ok_or_else(|| invalid_boolean_input(s)),
        other => Err(SQLError::TypeMismatch(format!(
            "cannot cast {other:?} to boolean"
        ))),
    }
}

pub(in crate::expr) use array::parse_pg_array_literal_with_work;
pub use array::{array_dimensions, parse_pg_array_literal, parse_pg_array_literal_with_control};
pub(in crate::expr) use array::{parse_pg_array_literal_with_input, ARRAY_SHAPE_DETAIL};
use binary_oid::{
    bytea_to_integer, cast_bytea, cast_named_oid, cast_oid, cast_unsigned_identifier,
};
pub(crate) use temporal::text_input_is_session_independent;
use temporal::{cast_temporal, TemporalCastTarget};

#[cfg(test)]
mod production_tests;
#[cfg(test)]
mod tests;
