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

pub(crate) fn ordinary_function_name(name: &str) -> &str {
    // The unqualified keyword can only have reached a FuncCall as a quoted identifier.
    if name == "extract" {
        "\"extract\""
    } else {
        name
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
