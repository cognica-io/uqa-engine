//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQLSTATE matching, row diagnostics, and `RAISE` formatting.

use crate::{expr::cast_value, plpgsql::condition_sqlstates, SQLError, SQLResult};
use uqa_core::Value;

pub fn unassigned_record(name: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "55000".into(),
        message: format!("record \"{name}\" is not assigned yet"),
        detail: Some("The tuple structure of a not-yet-assigned record is indeterminate.".into()),
        hint: None,
    }
}

pub fn missing_record_field(name: &str, field: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42703".into(),
        message: format!("record \"{name}\" has no field \"{field}\""),
    }
}

pub fn return_query_context_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: "cannot use RETURN QUERY in a non-SETOF function".into(),
    }
}

/// Copy one result row in declared output-column order. Positional result storage is authoritative when labels repeat; named rows are only the public compatibility carrier used by [`SQLResult::value_at`]'s final fallback.
pub fn result_row_values(result: &SQLResult, row: usize) -> Option<Vec<Value>> {
    (row < result.rows.len()).then(|| {
        (0..result.columns.len())
            .map(|column| result.value_at(row, column).cloned().unwrap_or(Value::Null))
            .collect()
    })
}

pub fn result_row_count(result: &SQLResult) -> Result<i64, SQLError> {
    let (raw_count, source) = if result.columns.is_empty() {
        (result.affected_rows, "affected-row")
    } else {
        (
            u64::try_from(result.rows.len()).map_err(|_| {
                SQLError::Internal(format!(
                    "result row count {} cannot be represented as u64",
                    result.rows.len()
                ))
            })?,
            "result-row",
        )
    };
    i64::try_from(raw_count).map_err(|_| {
        SQLError::Internal(format!(
            "{source} count {raw_count} exceeds PL/pgSQL's signed 64-bit ROW_COUNT range"
        ))
    })
}

pub fn strict_into_check(row_count: i64) -> Result<(), SQLError> {
    if row_count == 0 {
        return Err(SQLError::Routine {
            sqlstate: "P0002".into(),
            message: "query returned no rows".into(),
        });
    }
    if row_count > 1 {
        return Err(SQLError::Routine {
            sqlstate: "P0003".into(),
            message: "query returned more than one row".into(),
        });
    }
    Ok(())
}

pub fn to_i64_value(value: &Value) -> Result<i64, SQLError> {
    match cast_value(value, "bigint")? {
        Value::Int(v) => Ok(v),
        other => Err(SQLError::TypeMismatch(format!(
            "expected an integer, got {other:?}"
        ))),
    }
}

/// Message text exposed through SQLERRM: user-routine errors keep
/// their raw message, engine errors keep their display form.
pub fn routine_message(error: &SQLError) -> String {
    match error {
        SQLError::Routine { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

pub fn looks_like_sqlstate(text: &str) -> bool {
    text.len() == 5 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Match an exception arm's condition list against a `SQLSTATE`.
pub fn arm_matches(conditions: &[String], state: &str) -> Result<bool, SQLError> {
    for condition in conditions {
        if condition == "others" {
            // WHEN OTHERS catches everything except QUERY_CANCELED
            // and ASSERT_FAILURE, matching PostgreSQL.
            if state != "57014" && state != "P0004" {
                return Ok(true);
            }
            continue;
        }
        let mut known_condition = false;
        for mapped in condition_sqlstates(condition) {
            known_condition = true;
            if sqlstate_matches(mapped, state) {
                return Ok(true);
            }
        }
        if !known_condition {
            if looks_like_sqlstate(condition) {
                if sqlstate_matches(&condition.to_ascii_uppercase(), state) {
                    return Ok(true);
                }
            } else {
                return Err(SQLError::Internal(format!(
                    "unrecognized PL/pgSQL exception condition `{condition}`"
                )));
            }
        }
    }
    Ok(false)
}

pub fn sqlstate_matches(condition: &str, state: &str) -> bool {
    condition == state || (condition.ends_with("000") && state.get(..2) == condition.get(..2))
}

/// Substitute `%` placeholders in a RAISE format string.
pub fn format_raise_message(format: &str, args: &[Value]) -> Result<String, SQLError> {
    render_raise_message(format, args.iter().map(raise_text))
}

/// Consume each argument's SQL output in placeholder order.
pub fn render_raise_message(
    format: &str,
    mut arguments: impl ExactSizeIterator<Item = Result<String, SQLError>>,
) -> Result<String, SQLError> {
    let mut out = String::with_capacity(format.len() + 16);
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            out.push('%');
            continue;
        }
        let Some(text) = arguments.next() else {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: "too few parameters specified for RAISE".into(),
            });
        };
        out.push_str(&text?);
    }
    if arguments.len() != 0 {
        return Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "too many parameters specified for RAISE".into(),
        });
    }
    Ok(out)
}

/// Text form of a value inside a RAISE message (`NULL` renders as
/// `<NULL>`, booleans as `t` / `f`, arrays in brace form).
pub fn raise_text(value: &Value) -> Result<String, SQLError> {
    Ok(match value {
        Value::Null => "<NULL>".into(),
        Value::Datum(value) => return raise_text(&crate::expr::datums::read(value)?),
        Value::Void => String::new(),
        Value::Bool(b) => (if *b { "t" } else { "f" }).into(),
        Value::Int(v) => v.to_string(),
        Value::Float(v) => v.to_string(),
        Value::Decimal(v) => v.to_sql_string(),
        Value::Str(s) => s.clone(),
        Value::FixedChar(s) => s.trim_end_matches(' ').to_string(),
        Value::Temporal(t) => t.to_sql_string(),
        Value::Json(text) | Value::JsonB(text) => text.clone(),
        Value::Array(_)
        | Value::LegacyVector(_)
        | Value::BitString(_)
        | Value::TupleIdentifier(_)
        | Value::LogSequenceNumber(_) => crate::expr::value_to_string(value)?,
        Value::Extension(_) => return Err(crate::expr::missing_type_output()),
        Value::Enum(value) => return Err(crate::expr::catalog_output_required(value)),
        Value::Bytes(b) => {
            use std::fmt::Write as _;
            let mut out = String::with_capacity(2 + b.len() * 2);
            out.push_str("\\x");
            for byte in b {
                let _ = write!(out, "{byte:02x}");
            }
            out
        }
        Value::List(items) => {
            let inner = items
                .iter()
                .map(raise_text)
                .collect::<Result<Vec<_>, _>>()?
                .join(",");
            format!("{{{inner}}}")
        }
        Value::Row(items) => {
            let inner = items
                .iter()
                .map(raise_text)
                .collect::<Result<Vec<_>, _>>()?
                .join(",");
            format!("({inner})")
        }
        Value::Record(fields) => {
            let inner = fields
                .iter()
                .map(|(_, value)| raise_text(value))
                .collect::<Result<Vec<_>, _>>()?
                .join(",");
            format!("({inner})")
        }
        Value::Map(map) => serde_json::to_string(map).unwrap_or_else(|_| format!("{map:?}")),
    })
}

#[cfg(test)]
mod tests;
