//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind publication filters once against the declared relation and immutable builtin operations.

use super::{
    columns::is_system_column,
    dependencies::{walk_schema_expr_mut, walk_schema_expr_with_control},
    generated::virtual_security,
    indexes::{bind_predicate, row_schema, ExpressionSite},
    SchemaBindingContext,
};
use crate::{
    ast::{ColumnDef, Expr, GeneratedColumnKind},
    catalog::relation_attributes::column_number,
    SQLError,
};
use uqa_core::memory::ProductionControl;

fn invalid_filter(detail: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "0A000".into(),
        message: "invalid publication WHERE expression".into(),
        detail: Some(detail.into()),
        hint: None,
    }
}

pub(super) fn unsupported_filter() -> SQLError {
    invalid_filter("Only columns, constants, built-in operators, built-in data types, built-in collations, and immutable built-in functions are allowed.")
}

fn invalid_function() -> SQLError {
    invalid_filter("User-defined or built-in mutable functions are not allowed.")
}

pub fn publication_columns(
    columns: &[ColumnDef],
    table: &str,
    names: &[String],
) -> Result<Vec<i16>, SQLError> {
    let mut list = Vec::with_capacity(names.len());
    for name in names {
        let Some((position, column)) = columns
            .iter()
            .enumerate()
            .find(|(_, col)| col.name == *name)
        else {
            if is_system_column(name) {
                return Err(SQLError::Routine {
                    sqlstate: "42P10".into(),
                    message: format!(
                        r#"cannot use system column "{name}" in publication column list"#
                    ),
                });
            }
            return Err(SQLError::Routine {
                sqlstate: "42703".into(),
                message: format!(r#"column "{name}" of relation "{table}" does not exist"#),
            });
        };
        if column
            .generated
            .as_ref()
            .is_some_and(|g| g.kind == GeneratedColumnKind::Virtual)
        {
            return Err(SQLError::Routine {
                sqlstate: "42P10".into(),
                message: format!(
                    r#"cannot use virtual generated column "{name}" in publication column list"#
                ),
            });
        }
        let number = column_number(column, position)?;
        if list.contains(&number) {
            return Err(SQLError::Routine {
                sqlstate: "42710".into(),
                message: format!(r#"duplicate column "{name}" in publication column list"#),
            });
        }
        list.push(number);
    }
    list.sort_unstable();
    Ok(list)
}

pub fn bind_filter(
    context: &SchemaBindingContext<'_, '_>,
    table: &str,
    columns: &[ColumnDef],
    mut expr: Expr,
    control: &ProductionControl<'_>,
) -> Result<Expr, SQLError> {
    let engine = context.catalog;
    bind_predicate(
        engine,
        context.binding,
        table,
        &mut expr,
        ExpressionSite::Publication(columns),
        |ty| SQLError::Routine {
            sqlstate: "42804".into(),
            message: format!(
                "argument of PUBLICATION WHERE must be type boolean, not type {}",
                ty.display_name()
            ),
        },
    )?;
    walk_schema_expr_mut(&mut expr, &mut |node| {
        if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = node {
            if let Some(generated) = columns
                .iter()
                .find(|c| c.name == *name)
                .and_then(|c| c.generated.as_ref())
                .filter(|g| g.kind == GeneratedColumnKind::Virtual)
            {
                *node = (*generated.expression).clone();
            }
        }
        Ok(())
    })
    .map_err(SQLError::Internal)?;
    walk_schema_expr_with_control(&expr, control, &mut |node| {
        if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = node {
            if is_system_column(name.as_ref()) {
                return Err(invalid_filter("System columns are not allowed."));
            }
        }
        if virtual_security::user_function(engine, node) {
            return Err(invalid_function());
        }
        if virtual_security::node_has_user_defined_type(engine, columns, node)? {
            return Err(unsupported_filter());
        }
        Ok(())
    })?;
    let row_type = crate::FunctionTypeResolver::resolve_type_name(engine, table)?;
    let schema = row_schema(table, columns, row_type.as_ref())?;
    if !engine.plan_schema_expression(&expr, &schema)?.immutable {
        return Err(invalid_function());
    }
    Ok(expr)
}
