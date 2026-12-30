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
    Scalar(Source),
    Ordinary(crate::ColumnType),
    ReadText,
    Character {
        source: Source,
        target: crate::ColumnType,
    },
    CompositeText,
    Composite,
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
        let sql_source = match source {
            Source::Int2 => Some(ColumnType::SmallInteger),
            Source::Int4 => Some(ColumnType::Integer),
            Source::Int8 => Some(ColumnType::BigInteger),
            Source::Float8 => Some(ColumnType::DoublePrecision),
            Source::Text => Some(ColumnType::Text),
            Source::JSON => Some(ColumnType::JSON),
            Source::JSONB => Some(ColumnType::JSONB),
            _ => None,
        };
        if let Some(actual) = sql_source {
            if let ColumnType::Domain { oid, .. } = &ty {
                if AGEBaseType::from_oid(*oid) == Some(AGEBaseType::Value) {
                    return match source {
                        Source::Text => Ok(Self::ReadText),
                        Source::Int2 | Source::JSON => Err(unsupported(AGEBaseType::Value.name())),
                        _ => Ok(Self::AGType),
                    };
                }
            }
            if crate::type_resolution::explicit_type_compatible(&actual, &ty) {
                return Ok(Self::Ordinary(ty));
            }
            return Err(unsupported(
                crate::catalog::type_metadata::column_type_name(&ty),
            ));
        }
        match ty {
            ColumnType::SmallInteger if agtype => Ok(Self::Scalar(Source::Int2)),
            ColumnType::Integer if agtype || source == Source::Boolean => {
                Ok(Self::Scalar(Source::Int4))
            }
            ColumnType::BigInteger if agtype => Ok(Self::Scalar(Source::Int8)),
            ColumnType::DoublePrecision if agtype => Ok(Self::Scalar(Source::Float8)),
            ColumnType::Composite(ref row)
                if crate::catalog::composite_type::age_composite(source)
                    .is_some_and(|ty| ty.oid == row.oid) =>
            {
                Ok(Self::Composite)
            }
            ColumnType::Composite(ref row) => Err(unsupported(&row.name)),
            ColumnType::Text if composite => Ok(Self::CompositeText),
            ColumnType::Text => Ok(Self::Scalar(Source::Text)),
            ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
            | ColumnType::InternalChar
            | ColumnType::Name => Ok(Self::Character { source, target: ty }),
            ColumnType::Boolean if agtype || source == Source::Boolean => {
                Ok(Self::Scalar(Source::Boolean))
            }
            ColumnType::JSON if agtype || composite => Ok(Self::Scalar(Source::JSON)),
            ColumnType::JSONB if agtype || composite => Ok(Self::Scalar(Source::JSONB)),
            ColumnType::Domain { oid, .. } => match AGEBaseType::from_oid(oid) {
                Some(AGEBaseType::Value) => Ok(Self::AGType),
                Some(AGEBaseType::GraphID) if agtype || source == Source::GraphID => {
                    Ok(Self::Scalar(Source::GraphID))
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
            Self::ReadText => match value {
                Value::Str(text) => Ok(Value::Str(agtype::render(&agtype::decode_text(&text)?))),
                _ => Err(SQLError::Internal("expected a text cast result".into())),
            },
            Self::Scalar(output) => Ok(crate::catalog::builtin_routines::AGECast::sql_result(
                *output,
                value,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?
            .into_uncontrolled()
            .expect("ordinary SQL conversion")),
            Self::Ordinary(target) => crate::expr::cast_value(&value, &target.sql_name()),
            Self::CompositeText => composite_text(&value),
            Self::Composite => composite_record(&value),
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
        }
    }
}

fn composite_text(value: &Value) -> Result<Value, SQLError> {
    crate::expr::value_to_string(&composite_record(value)?).map(Value::Str)
}

fn composite_record(value: &Value) -> Result<Value, SQLError> {
    let (Some(kind), Value::Map(map)) = (agtype::entity_kind(value), value) else {
        return Err(SQLError::Internal("expected a matched graph entity".into()));
    };
    let fields = kind
        .fields()
        .iter()
        .map(|field| {
            let name = field.name();
            let value = map.get(name).unwrap_or(&Value::Null);
            let value = if field.graph_id() {
                value.clone()
            } else {
                Value::Str(agtype::render(value))
            };
            (name.to_owned(), value)
        })
        .collect::<Vec<_>>();
    Ok(Value::Record(uqa_core::RecordValue::from_parts(
        fields,
        Some(crate::catalog::ag_catalog_type_oid(kind.name())),
    )))
}

/// Coerce a single Cypher value without a session catalog.
pub fn coerce_to_column_type(
    value: Value,
    declared: &str,
    column: &str,
) -> Result<Value, SQLError> {
    ColumnCoercion::bind(declared, column, None)?.apply(value)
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
