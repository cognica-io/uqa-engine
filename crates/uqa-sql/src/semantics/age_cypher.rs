//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL argument rules and result-column conversions for Apache AGE Cypher calls.

use std::collections::BTreeMap;

use uqa_core::{agtype, Value};

use crate::{SQLError, ScalarExpr};

/// Validate the call shape before any graph state is inspected.
pub fn analyze_call(
    args: &[ScalarExpr],
    evaluated: &[Value],
    column_aliases: &[String],
) -> Result<(String, String), SQLError> {
    if !(2..=3).contains(&evaluated.len()) {
        return Err(SQLError::TypeMismatch(
            "cypher requires 2-3 args (graph_name, query_string[, parameters])".into(),
        ));
    }
    if column_aliases.is_empty() {
        return Err(SQLError::TypeMismatch(
            "cypher requires a record definition: AS (column agtype, ...)".into(),
        ));
    }
    if args.len() == 3 && !is_valid_parameter_expr(&args[2]) {
        return Err(SQLError::TypeMismatch(
            "cypher parameters must be supplied through an SQL parameter".into(),
        ));
    }

    let graph = match &evaluated[0] {
        Value::Str(s) => s.clone(),
        _ => {
            return Err(SQLError::TypeMismatch(
                "cypher.graph_name must be string".into(),
            ))
        }
    };
    let query = match &evaluated[1] {
        Value::Str(s) => s.clone(),
        _ => {
            return Err(SQLError::TypeMismatch(
                "cypher.query_string must be string".into(),
            ))
        }
    };
    Ok((graph, query))
}

/// Conversion selected when binding an AGE result column.
pub enum ColumnCoercion {
    Agtype,
    Integer { min: i64, max: i64 },
    Float,
    Text,
    Boolean,
}

impl ColumnCoercion {
    /// An omitted declaration or an unqualified AGE type outside the search path uses the extension's default output. A catalog match takes precedence.
    pub fn bind(
        declared: &str,
        column: &str,
        catalog: Option<&dyn crate::expr::EngineHook>,
    ) -> Result<Self, SQLError> {
        use crate::ColumnType;
        if declared.is_empty() {
            return Ok(Self::Agtype);
        }
        let resolved = catalog
            .map(|catalog| catalog.resolve_type_name(declared))
            .transpose()
            .map_err(SQLError::Internal)?
            .flatten();
        let unsupported = || {
            SQLError::TypeMismatch(format!(
                "cannot cast type agtype to {declared} for column \"{column}\""
            ))
        };
        let ty = if let Some(ty) = resolved {
            ty
        } else {
            let default = crate::catalog::age_agtype();
            if matches!(&default, ColumnType::Domain { name, .. } if name == declared) {
                return Ok(Self::Agtype);
            }
            ColumnType::from_sql_name(declared).map_err(|_| unsupported())?
        };
        match ty {
            ColumnType::SmallInteger => Ok(Self::Integer {
                min: i64::from(i16::MIN),
                max: i64::from(i16::MAX),
            }),
            ColumnType::Integer => Ok(Self::Integer {
                min: i64::from(i32::MIN),
                max: i64::from(i32::MAX),
            }),
            ColumnType::BigInteger => Ok(Self::Integer {
                min: i64::MIN,
                max: i64::MAX,
            }),
            ColumnType::Real | ColumnType::DoublePrecision => Ok(Self::Float),
            ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
            | ColumnType::InternalChar
            | ColumnType::Name => Ok(Self::Text),
            ColumnType::Boolean => Ok(Self::Boolean),
            ColumnType::Domain { .. } if ty == crate::catalog::age_agtype() => Ok(Self::Agtype),
            _ => Err(unsupported()),
        }
    }

    pub fn apply(&self, value: Value) -> Result<Value, SQLError> {
        match self {
            Self::Agtype => Ok(match value {
                Value::Null => Value::Null,
                other => Value::Str(agtype::render(&other)),
            }),
            Self::Integer { min, max } => coerce_int(value, *min, *max),
            Self::Float => coerce_float(value),
            Self::Text => coerce_text(value),
            Self::Boolean => coerce_bool(value),
        }
    }
}

/// Coerce a single Cypher value without a session catalog.
pub fn coerce_to_column_type(
    value: Value,
    declared: &str,
    column: &str,
) -> Result<Value, SQLError> {
    ColumnCoercion::bind(declared, column, None)?.apply(value)
}

/// Re-parse a string operand as an agtype scalar, mirroring AGE's
/// string-to-agtype cast path (`'42'::int` works, `'abc'::int` raises
/// `invalid input syntax for type agtype`).
fn parse_agtype_scalar(s: &str) -> Result<Value, SQLError> {
    let trimmed = s.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        return Ok(Value::Int(n));
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        return Ok(Value::Float(f));
    }
    match trimmed {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        "null" => Ok(Value::Null),
        _ => Err(SQLError::TypeMismatch(format!(
            "invalid input syntax for type agtype: expected agtype value, but found \"{s}\""
        ))),
    }
}

fn coerce_int(value: Value, min: i64, max: i64) -> Result<Value, SQLError> {
    let out = match value {
        Value::Null => return Ok(Value::Null),
        Value::Int(n) => n,
        // PostgreSQL float -> int casts round half to even.
        Value::Float(f) => {
            let rounded = f.round_ties_even();
            let above_max = if max == i64::MAX {
                rounded >= 9_223_372_036_854_775_808.0
            } else {
                rounded > max as f64
            };
            if !rounded.is_finite() || rounded < min as f64 || above_max {
                return Err(SQLError::TypeMismatch("integer out of range".into()));
            }
            rounded as i64
        }
        Value::Bool(b) => i64::from(b),
        Value::Str(s) => {
            return coerce_int(parse_agtype_scalar(&s)?, min, max);
        }
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "cannot cast agtype {} to type integer",
                agtype::agtype_type_name(&other)
            )));
        }
    };
    if out < min || out > max {
        return Err(SQLError::TypeMismatch("integer out of range".into()));
    }
    Ok(Value::Int(out))
}

fn coerce_float(value: Value) -> Result<Value, SQLError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Int(n) => Ok(Value::Float(n as f64)),
        Value::Float(f) => Ok(Value::Float(f)),
        Value::Str(s) => coerce_float(parse_agtype_scalar(&s)?),
        other => Err(SQLError::TypeMismatch(format!(
            "cannot cast agtype {} to type float",
            agtype::agtype_type_name(&other)
        ))),
    }
}

fn coerce_text(value: Value) -> Result<Value, SQLError> {
    match value {
        Value::Null => Ok(Value::Null),
        // Strings pass through raw (no JSON quoting) as text.
        Value::Str(s) => Ok(Value::Str(s)),
        other => {
            // AGE refuses to cast graph entities to text.
            if agtype::entity_kind(&other).is_some() {
                return Err(SQLError::TypeMismatch(format!(
                    "agtype_value_to_text: unsupported argument agtype {}",
                    agtype::agtype_type_ordinal(&other)
                )));
            }
            Ok(Value::Str(agtype::render(&other)))
        }
    }
}

fn coerce_bool(value: Value) -> Result<Value, SQLError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Bool(b) => Ok(Value::Bool(b)),
        other => Err(SQLError::TypeMismatch(format!(
            "cannot cast agtype {} to type boolean",
            agtype::agtype_type_name(&other)
        ))),
    }
}

fn is_valid_parameter_expr(expr: &ScalarExpr) -> bool {
    matches!(
        expr,
        ScalarExpr::Param(_)
            | ScalarExpr::Literal(Value::Null)
            | ScalarExpr::TypedLiteral {
                parameter_index: Some(_),
                ..
            }
    )
}

pub fn parameter_map(value: &Value) -> Result<BTreeMap<String, Value>, SQLError> {
    match value {
        Value::Null => Ok(BTreeMap::new()),
        Value::Map(map) => Ok(map.clone()),
        Value::Str(s) | Value::Json(s) | Value::JsonB(s) => {
            let parsed = serde_json::from_str::<serde_json::Value>(s)
                .map_err(|e| SQLError::TypeMismatch(format!("invalid cypher parameters: {e}")))?;
            match crate::assignment::conversion::json_to_core_value(parsed) {
                Value::Map(map) => Ok(map),
                _ => Err(SQLError::TypeMismatch(
                    "cypher parameters must be a map".into(),
                )),
            }
        }
        _ => Err(SQLError::TypeMismatch(
            "cypher parameters must be a map".into(),
        )),
    }
}
