//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` type display with nullable typmods and catalog-visible names.

use super::{
    format_catalog_identifier, format_regtype, regtype_output_catalog, CatalogContext,
    OutputVisibility, RegtypeOutputCatalog, SQLError, Value,
};
use uqa_sql::ColumnType;

mod production;
pub use production::format_type_name_with_control;

/// The name `PostgreSQL`'s `format_type_be` gives a type in messages: a built-in type by its SQL name without type modifiers, and a domain by its name, qualified only when the search path does not find it.
pub fn format_type_name(context: &CatalogContext<'_>, ty: &ColumnType) -> Result<String, SQLError> {
    let oid = uqa_sql::catalog::type_metadata::pg_type_oid(ty);
    if oid == 0 {
        return Ok(ty.regtype_name());
    }
    match format_type_value(context, &[Value::Int(oid), Value::Null])? {
        Value::Str(name) => Ok(name),
        other => Err(SQLError::Internal(format!(
            "format_type of type {oid} returned {other:?}"
        ))),
    }
}

pub fn format_type_value(context: &CatalogContext<'_>, args: &[Value]) -> Result<Value, SQLError> {
    let [oid, modifier] = args else {
        return Err(SQLError::BadArity {
            name: "format_type".into(),
            expected: "2".into(),
            actual: args.len(),
        });
    };
    let oid = match oid {
        Value::Null => return Ok(Value::Null),
        Value::Int(oid) => *oid,
        _ => return Err(SQLError::TypeMismatch("format_type requires an oid".into())),
    };
    if oid == 0 {
        return Ok(Value::Str("-".into()));
    }
    let modifier = match modifier {
        Value::Null => None,
        Value::Int(value) => Some(*value),
        _ => {
            return Err(SQLError::TypeMismatch(
                "format_type requires an integer typmod".into(),
            ))
        }
    };
    let catalog = regtype_output_catalog(context)?;
    let visibility = OutputVisibility::from_context(context)?;
    format_catalog_type(&catalog, &visibility, oid, modifier).map(Value::Str)
}

pub(super) fn format_catalog_type(
    catalog: &RegtypeOutputCatalog,
    visibility: &OutputVisibility,
    oid: i64,
    modifier: Option<i64>,
) -> Result<String, SQLError> {
    spell_type(catalog, Some(visibility), oid, modifier)
}

/// Object identities use SQL type spellings where the grammar fixes the
/// namespace. Every other name includes the owning namespace.
pub(in crate::catalog::projection) fn identity_type(
    context: &CatalogContext<'_>,
    oid: u32,
) -> Result<String, SQLError> {
    let catalog = regtype_output_catalog(context)?;
    spell_type(&catalog, None, i64::from(oid), None)
}

fn spell_type(
    catalog: &RegtypeOutputCatalog,
    visibility: Option<&OutputVisibility>,
    oid: i64,
    modifier: Option<i64>,
) -> Result<String, SQLError> {
    use ColumnType as T;
    let Some(entry) = catalog.types.get(&oid) else {
        return Ok("???".into());
    };
    let array = catalog
        .types
        .get(&entry.element_oid)
        .is_some_and(|element| element.array_oid == oid);
    let oid = if array { entry.element_oid } else { oid };
    let default = |identifier: bool| {
        match visibility {
            Some(path) if identifier => format_catalog_identifier(path, catalog, oid),
            Some(path) => format_regtype(path, catalog, oid),
            None => catalog.types.get(&oid).and_then(|base| {
                let schema = super::namespace_name(catalog, base.namespace_oid)?;
                Some(super::qualified_name(schema, &base.name))
            }),
        }
        .unwrap_or_else(|| "???".into())
    };
    let with_modifier = modifier.filter(|modifier| *modifier >= 0);
    let scalar = u32::try_from(oid)
        .ok()
        .and_then(uqa_sql::catalog::type_metadata::builtin_scalar_type);
    let mut name = match scalar {
        Some(
            ty @ (T::Boolean
            | T::BigInteger
            | T::SmallInteger
            | T::Integer
            | T::Real
            | T::DoublePrecision
            | T::JSON),
        ) => ty.regtype_name(),
        Some(T::Bit(_)) => match modifier {
            Some(modifier) if modifier >= 0 => format!("bit({modifier})"),
            Some(_) => default(true),
            None => "bit".into(),
        },
        Some(T::VarBit(_)) => {
            with_modifier.map_or_else(|| "bit varying".into(), |m| format!("bit varying({m})"))
        }
        Some(ty @ (T::Varchar(_) | T::Character(_) | T::Bpchar)) => {
            let name = if matches!(ty, T::Varchar(_)) {
                "character varying".into()
            } else if modifier.is_some() && with_modifier.is_none() {
                default(true)
            } else {
                "character".into()
            };
            match with_modifier.filter(|modifier| *modifier >= 4) {
                Some(modifier) => format!("{name}({})", modifier - 4),
                None => name,
            }
        }
        Some(T::Numeric { .. }) => match with_modifier.filter(|modifier| *modifier >= 4) {
            Some(modifier) => {
                let encoded = modifier - 4;
                let precision = (encoded >> 16) & 65535;
                let scale = ((encoded & 2047) ^ 1024) - 1024;
                format!("numeric({precision},{scale})")
            }
            None => "numeric".into(),
        },
        Some(ty @ (T::Time | T::TimeTz | T::Timestamp | T::TimestampTz)) => {
            let base = if matches!(ty, T::Time | T::TimeTz) {
                "time"
            } else {
                "timestamp"
            };
            let zone = if matches!(ty, T::TimeTz | T::TimestampTz) {
                "with"
            } else {
                "without"
            };
            let precision =
                with_modifier.map_or_else(String::new, |modifier| format!("({modifier})"));
            format!("{base}{precision} {zone} time zone")
        }
        Some(T::Interval) => interval_name(with_modifier)?,
        _ => match with_modifier {
            Some(modifier) => format!("{}({modifier})", default(false)),
            None => default(false),
        },
    };
    if array {
        name.push_str("[]");
    }
    Ok(name)
}

fn interval_name(modifier: Option<i64>) -> Result<String, SQLError> {
    let Some(modifier) = modifier else {
        return Ok("interval".into());
    };
    let fields = (modifier >> 16) & 32767;
    let precision = modifier & 65535;
    let range = match fields {
        4 => " year",
        2 => " month",
        8 => " day",
        1024 => " hour",
        2048 => " minute",
        4096 => " second",
        6 => " year to month",
        1032 => " day to hour",
        3080 => " day to minute",
        7176 => " day to second",
        3072 => " hour to minute",
        7168 => " hour to second",
        6144 => " minute to second",
        32767 => "",
        _ => {
            return Err(SQLError::Internal(format!(
                "invalid INTERVAL typmod: 0x{modifier:x}"
            )))
        }
    };
    let precision = if precision == 65535 {
        String::new()
    } else {
        format!("({precision})")
    };
    Ok(format!("interval{range}{precision}"))
}
