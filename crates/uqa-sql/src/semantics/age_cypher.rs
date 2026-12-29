//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL argument rules and result-column conversions for Apache AGE Cypher calls.

use std::collections::BTreeMap;

use uqa_core::{
    agtype::{self, CypherResultType as Source},
    Value,
};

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
    AGType,
    GraphID,
    JSON {
        binary: bool,
    },
    Character {
        source: Source,
        target: crate::ColumnType,
    },
    CompositeText,
    Integer {
        min: i64,
        max: i64,
    },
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
        Self::bind_source(Source::AGType, declared, column, catalog)
    }

    /// Select the conversion for a particular analyzed Cypher result. The
    /// physical integer and string carriers do not determine castability.
    pub fn bind_source(
        source: Source,
        declared: &str,
        column: &str,
        catalog: Option<&dyn crate::expr::EngineHook>,
    ) -> Result<Self, SQLError> {
        use crate::{catalog::AGEBaseType, ColumnType};
        if declared.is_empty() {
            return Ok(Self::AGType);
        }
        let resolved = catalog
            .map(|catalog| catalog.resolve_type_name(declared))
            .transpose()
            .map_err(SQLError::Internal)?
            .flatten();
        let unsupported = |target: &str| SQLError::Routine {
            sqlstate: "42846".into(),
            message: format!(
                "cannot cast type {} to {target} for column \"{column}\"",
                source.name()
            ),
        };
        let ty = if let Some(ty) = resolved {
            ty
        } else if let Some(age) = AGEBaseType::ALL
            .into_iter()
            .find(|age| age.name() == declared)
        {
            age.column_type()
        } else {
            ColumnType::from_sql_name(declared).map_err(|_| unsupported(declared))?
        };
        let agtype = source == Source::AGType;
        let composite = matches!(source, Source::Vertex | Source::Edge);
        match ty {
            ColumnType::SmallInteger if agtype => Ok(Self::Integer {
                min: i64::from(i16::MIN),
                max: i64::from(i16::MAX),
            }),
            ColumnType::Integer if agtype || source == Source::Boolean => Ok(Self::Integer {
                min: i64::from(i32::MIN),
                max: i64::from(i32::MAX),
            }),
            ColumnType::BigInteger if agtype => Ok(Self::Integer {
                min: i64::MIN,
                max: i64::MAX,
            }),
            ColumnType::DoublePrecision if agtype => Ok(Self::Float),
            ColumnType::Text if composite => Ok(Self::CompositeText),
            ColumnType::Text => Ok(Self::Text),
            ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
            | ColumnType::InternalChar
            | ColumnType::Name => Ok(Self::Character { source, target: ty }),
            ColumnType::Boolean if agtype || source == Source::Boolean => Ok(Self::Boolean),
            ColumnType::JSON | ColumnType::JSONB if agtype || composite => Ok(Self::JSON {
                binary: ty == ColumnType::JSONB,
            }),
            ColumnType::Domain { oid, .. } => match AGEBaseType::from_oid(oid) {
                Some(AGEBaseType::Value) => Ok(Self::AGType),
                Some(AGEBaseType::GraphID) if agtype || source == Source::GraphID => {
                    Ok(Self::GraphID)
                }
                Some(other) => Err(unsupported(other.name())),
                None => Err(unsupported(declared)),
            },
            _ => Err(unsupported(
                crate::catalog::type_metadata::column_type_name(&ty),
            )),
        }
    }

    pub fn apply(&self, value: Value) -> Result<Value, SQLError> {
        if value == Value::Null {
            return Ok(Value::Null);
        }
        match self {
            Self::AGType => Ok(Value::Str(agtype::render(&value))),
            Self::GraphID => match value {
                Value::Int(_) => Ok(value),
                other => Err(invalid_cast(&other, "type graphid")),
            },
            Self::JSON { binary } => {
                if !matches!(
                    &value,
                    Value::Map(_) | Value::List(_) | Value::Array(_) | Value::Str(_)
                ) {
                    return Err(invalid_cast(&value, "json"));
                }
                let text = Value::Str(agtype::render_json(&value));
                Ok(crate::expr::cast_json_value_with_control(
                    &text,
                    *binary,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                )?
                .into_uncontrolled()
                .expect("ordinary JSON conversion"))
            }
            Self::CompositeText => composite_text(&value),
            Self::Character { source, target } => {
                let text = match source {
                    Source::Vertex | Source::Edge => composite_text(&value)?,
                    Source::Boolean if *target == crate::ColumnType::Name => {
                        Value::Str(crate::result::format_postgres_text(
                            &value,
                            &crate::ColumnType::Boolean,
                            None,
                        )?)
                    }
                    Source::Boolean => value,
                    _ => Value::Str(agtype::render(&value)),
                };
                crate::expr::cast_value(&text, &target.sql_name())
            }
            Self::Integer { min, max } => coerce_int(value, *min, *max),
            Self::Float => coerce_float(value),
            Self::Text => coerce_text(value),
            Self::Boolean => coerce_bool(value),
        }
    }
}

fn composite_text(value: &Value) -> Result<Value, SQLError> {
    let (Some(kind), Value::Map(map)) = (agtype::entity_kind(value), value) else {
        return Err(SQLError::Internal("expected a matched graph entity".into()));
    };
    let fields = kind
        .fields()
        .iter()
        .map(|name| {
            let field = map.get(*name).unwrap_or(&Value::Null);
            ((*name).to_owned(), Value::Str(agtype::render(field)))
        })
        .collect::<Vec<_>>();
    crate::expr::value_to_string(&Value::Record(fields.into())).map(Value::Str)
}

fn invalid(message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message,
    }
}
fn invalid_cast(value: &Value, target: &str) -> SQLError {
    let kind = match value {
        Value::List(_) | Value::Array(_) => "array",
        Value::Map(_) if agtype::entity_kind(value).is_none() => "object",
        _ => agtype::agtype_type_name(value),
    };
    invalid(format!("cannot cast agtype {kind} to {target}"))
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
        _ => Err(SQLError::Diagnostic {
            sqlstate: "22P02".into(),
            message: "invalid input syntax for type agtype".into(),
            detail: Some(format!("Expected agtype value, but found \"{s}\".")),
            hint: None,
        }),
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
        other => return Err(invalid_cast(&other, "type int")),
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
        Value::Str(_) => {
            crate::expr::cast_value(&value, &crate::ColumnType::DoublePrecision.sql_name())
        }
        other => Err(invalid_cast(&other, "type float")),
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
                return Err(invalid(format!(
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
        other => Err(invalid_cast(&other, "type boolean")),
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
