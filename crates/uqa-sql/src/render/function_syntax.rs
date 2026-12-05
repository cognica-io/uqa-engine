//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Written SQL function syntax, independent of overload identity.

use uqa_core::Value;

use crate::{ast::Expr, SQLError};

pub(crate) fn extract_fields(args: &[Expr]) -> Result<(&str, &Expr), SQLError> {
    let [field, source] = args else {
        return Err(SQLError::Internal("EXTRACT requires two operands".into()));
    };
    let mut field = field;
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
            "EXTRACT field is not a text constant".into(),
        ));
    };
    Ok((field, source))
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
