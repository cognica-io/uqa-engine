//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Written SQL function syntax, independent of overload identity.

use uqa_core::Value;

use crate::{ast::Expr, SQLError};

pub(crate) fn syntax_literal(mut field: &Expr) -> Result<&str, SQLError> {
    while let Expr::Cast { expr, .. } = field {
        field = expr;
    }
    let (Expr::Literal(Value::Str(field))
    | Expr::TypedLiteral {
        value: Value::Str(field),
        ..
    }) = field
    else {
        return Err(SQLError::Internal(
            "SQL syntax operand is not a text constant".into(),
        ));
    };
    Ok(field)
}

pub(crate) fn ordinary_function_name<'a>(
    name: &'a str,
    binding: Option<&crate::ast::FunctionBinding>,
) -> std::borrow::Cow<'a, str> {
    if let Some(kind) = binding.and_then(crate::ast::FunctionBinding::conditional_expression) {
        kind.name().to_ascii_uppercase().into()
    } else if name.contains('.') || name.starts_with('"') {
        name.into()
    } else {
        crate::expr::quote_ident(name).into()
    }
}

/// Compose a routine call after its arguments, ordering expressions and optional filter have been rendered in the caller's namespace.
pub(crate) fn call_sql(
    name: &str,
    mut arguments: String,
    distinct: bool,
    order: Option<&str>,
    within_group: bool,
    filter: Option<&str>,
) -> String {
    use std::fmt::Write;
    if distinct {
        arguments.insert_str(0, "DISTINCT ");
    }
    if let Some(order) = order.filter(|_| !within_group) {
        if !arguments.is_empty() {
            arguments.push(' ');
        }
        write!(arguments, "ORDER BY {order}").expect("String write");
    }
    let mut call = format!("{name}({arguments})");
    if let Some(order) = order.filter(|_| within_group) {
        write!(call, " WITHIN GROUP (ORDER BY {order})").expect("String write");
    }
    if let Some(filter) = filter {
        write!(call, " FILTER (WHERE {filter})").expect("String write");
    }
    call
}

/// Render the SQL-standard spelling shared by the parser tree, executable
/// expressions and catalog nodes. The caller supplies scope-aware operands.
pub fn standard_function_sql<'a, T>(
    syntax: crate::ast::FunctionCallSyntax,
    arguments: &'a [T],
    mut operand: impl FnMut(&'a T) -> Result<String, SQLError>,
    literal: impl Fn(&'a T) -> Result<&'a str, SQLError>,
    quote_field: bool,
) -> Result<String, SQLError> {
    use crate::ast::FunctionCallSyntax as S;
    match (syntax, arguments) {
        (S::XMLExists, [path, document]) => Ok(format!(
            "XMLEXISTS(({}) PASSING ({}))",
            operand(path)?,
            operand(document)?
        )),
        (S::Position, [source, needle]) => Ok(format!(
            "POSITION(({}) IN ({}))",
            operand(needle)?,
            operand(source)?
        )),
        (S::Overlay, [source, replacement, start, tail @ ..]) if tail.len() <= 1 => {
            let mut sql = format!(
                "OVERLAY({} PLACING {} FROM {}",
                operand(source)?,
                operand(replacement)?,
                operand(start)?
            );
            finish_length(&mut sql, tail.first().map(&mut operand).transpose()?);
            Ok(sql)
        }
        (S::TrimBoth | S::TrimLeading | S::TrimTrailing, [source, tail @ ..])
            if tail.len() <= 1 =>
        {
            let side = match syntax {
                S::TrimLeading => "LEADING",
                S::TrimTrailing => "TRAILING",
                _ => "BOTH",
            };
            let mut sql = format!("TRIM({side}");
            if let Some(set) = tail.first() {
                sql.push(' ');
                sql.push_str(&operand(set)?);
            }
            sql.push_str(" FROM ");
            sql.push_str(&operand(source)?);
            sql.push(')');
            Ok(sql)
        }
        (S::Substring, [source, start, tail @ ..]) if tail.len() <= 1 => {
            let mut sql = format!("SUBSTRING({} FROM {}", operand(source)?, operand(start)?);
            finish_length(&mut sql, tail.first().map(&mut operand).transpose()?);
            Ok(sql)
        }
        (S::SimilarSubstring, [source, pattern, escape]) => Ok(format!(
            "SUBSTRING({} SIMILAR {} ESCAPE {})",
            operand(source)?,
            operand(pattern)?,
            operand(escape)?
        )),
        (S::TimeZone, [value]) => Ok(format!("({} AT LOCAL)", operand(value)?)),
        (S::TimeZone, [zone, value]) => Ok(format!(
            "({} AT TIME ZONE {})",
            operand(value)?,
            operand(zone)?
        )),
        (S::Overlaps, [a, b, c, d]) => Ok(format!(
            "(({}, {}) OVERLAPS ({}, {}))",
            operand(a)?,
            operand(b)?,
            operand(c)?,
            operand(d)?
        )),
        (S::CollationFor, [value]) => Ok(format!("COLLATION FOR ({})", operand(value)?)),
        (S::SystemUser, []) => Ok("SYSTEM_USER".to_owned()),
        (S::Extract, [field, source]) => {
            let field = literal(field)?;
            let field = if quote_field {
                super::string_literal(field)
            } else {
                field.to_owned()
            };
            Ok(format!("EXTRACT({field} FROM {})", operand(source)?))
        }
        (S::Normalize | S::IsNormalized, [source, tail @ ..]) if tail.len() <= 1 => {
            let source = operand(source)?;
            let form = tail.first().map(literal).transpose()?;
            Ok(match (syntax, form) {
                (S::Normalize, Some(form)) => format!("NORMALIZE({source}, {form})"),
                (S::Normalize, None) => format!("NORMALIZE({source})"),
                (_, Some(form)) => format!("({source} IS {form} NORMALIZED)"),
                (_, None) => format!("({source} IS NORMALIZED)"),
            })
        }
        _ => Err(SQLError::Internal(
            "invalid arguments for SQL function syntax".into(),
        )),
    }
}

fn finish_length(sql: &mut String, length: Option<String>) {
    if let Some(length) = length {
        sql.push_str(" FOR ");
        sql.push_str(&length);
    }
    sql.push(')');
}
