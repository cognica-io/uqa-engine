//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind stored table expressions against the declared row type and their SQL context.

use super::{generated::bind_schema_column_references, SchemaExpressionCatalog};
use crate::plan::ExpressionPlan;
use crate::RowSchema;
use crate::{ast::Expr, binding::context::BindingContext, ColumnType, SQLError};

pub fn prepare_index_expression(
    engine: &dyn SchemaExpressionCatalog,
    binding: &BindingContext<'_>,
    table: &str,
    expression: &mut Expr,
) -> Result<ColumnType, SQLError> {
    let ty = bind_key_expression(engine, binding, table, expression, ExpressionSite::IndexKey)?;
    let natural = plan_index_expression(engine, table, expression, false)?;
    index_key_collation(engine, ty.as_ref(), natural, None, None)?;
    if let Some(ty) = ty {
        return Ok(ty);
    }
    *expression = Expr::Cast {
        implicit: true,
        expr: Box::new(expression.clone()),
        ty: "text".into(),
    };
    Ok(ColumnType::Text)
}

pub fn prepare_index_predicate(
    engine: &dyn SchemaExpressionCatalog,
    binding: &BindingContext<'_>,
    table: &str,
    expression: &mut Expr,
) -> Result<(), SQLError> {
    bind_index_predicate(engine, binding, table, expression)?;
    plan_index_expression(engine, table, expression, true).map(|_| ())
}

pub(super) fn bind_index_predicate(
    engine: &dyn SchemaExpressionCatalog,
    binding: &BindingContext<'_>,
    table: &str,
    expression: &mut Expr,
) -> Result<(), SQLError> {
    bind_predicate(
        engine,
        binding,
        table,
        expression,
        ExpressionSite::IndexPredicate,
        |_| SQLError::TypeMismatch("argument of WHERE must be type boolean".into()),
    )
}

pub(super) fn bind_predicate(
    engine: &dyn SchemaExpressionCatalog,
    binding: &BindingContext<'_>,
    table: &str,
    expression: &mut Expr,
    site: ExpressionSite<'_>,
    type_error: impl FnOnce(&ColumnType) -> SQLError,
) -> Result<(), SQLError> {
    match bind_key_expression(engine, binding, table, expression, site)? {
        Some(ref ty) if crate::type_resolution::base_type(ty) == &ColumnType::Boolean => Ok(()),
        None => {
            if let Expr::Literal(value) = expression {
                *value = crate::expr::cast_value(value, "boolean")?;
            }
            Ok(())
        }
        Some(ty) => Err(type_error(&ty)),
    }
}

pub(super) enum ExpressionSite<'a> {
    IndexKey,
    IndexPredicate,
    Statistics(&'a [crate::ast::ColumnDef]),
    Publication(&'a [crate::ast::ColumnDef]),
}

pub(super) fn bind_key_expression(
    engine: &dyn SchemaExpressionCatalog,
    binding: &BindingContext<'_>,
    table: &str,
    expression: &mut Expr,
    site: ExpressionSite<'_>,
) -> Result<Option<ColumnType>, SQLError> {
    let context = match site {
        ExpressionSite::IndexKey => "index expression",
        ExpressionSite::IndexPredicate => "index predicate",
        ExpressionSite::Statistics(_) => "statistics expression",
        ExpressionSite::Publication(_) => "WHERE",
    };
    let mut plan = ExpressionPlan::lower(expression.clone());
    if !plan.subqueries.is_empty() {
        if matches!(site, ExpressionSite::Publication(_)) {
            return Err(super::publications::unsupported_filter());
        }
        return Err(expression_error(
            "0A000",
            format!("cannot use subquery in {context}"),
        ));
    }
    let plural = if matches!(site, ExpressionSite::Publication(_)) {
        ""
    } else {
        "s"
    };
    if crate::semantics::aggregates::contains_aggregate(engine, &plan.scalar) {
        return Err(expression_error(
            "42803",
            format!("aggregate functions are not allowed in {context}{plural}"),
        ));
    }
    if crate::semantics::windows::expr_has_window(&plan.scalar) {
        return Err(expression_error(
            "42P20",
            format!("window functions are not allowed in {context}{plural}"),
        ));
    }
    let columns = match site {
        ExpressionSite::Statistics(columns) | ExpressionSite::Publication(columns) => {
            std::borrow::Cow::Borrowed(columns)
        }
        ExpressionSite::IndexKey | ExpressionSite::IndexPredicate => std::borrow::Cow::Owned(
            engine
                .schema_expression_columns(table)?
                .ok_or_else(|| SQLError::UnknownTable(table.into()))?,
        ),
    };
    let relation =
        uqa_core::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    *expression = super::expressions::bind_relation_row_references(
        expression,
        table,
        &relation.name,
        &relation.name,
        &columns,
    )?;
    bind_schema_column_references(expression, &relation.name);
    bind_schema_column_references(expression, table);
    plan.scalar = ExpressionPlan::lower(expression.clone()).scalar;
    let row_type = crate::FunctionTypeResolver::resolve_type_name(engine, table)?;
    let schema = match site {
        ExpressionSite::Statistics(_) | ExpressionSite::Publication(_) => {
            super::constraints::row_policy_schema_with_control(
                &relation.name,
                &columns,
                row_type.as_ref(),
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?
        }
        ExpressionSite::IndexKey | ExpressionSite::IndexPredicate => {
            row_schema(table, &columns, row_type.as_ref())?
        }
    };
    if crate::semantics::sets::validation::expression_may_return_set(
        engine,
        engine,
        &plan.scalar,
        &schema,
        &[],
    )? {
        return Err(expression_error(
            "0A000",
            format!("set-returning functions are not allowed in {context}{plural}"),
        ));
    }
    let lowered = plan.clone();
    let ty = crate::binding::bind_expression_plan_routines_for_storage(
        engine,
        &mut plan,
        &[],
        binding,
        &schema,
    )?;
    let sites = crate::binding::syntax_sites::expression_syntax_sites(&lowered, &plan)?;
    crate::catalog::stored_ast::bind_stored_expression_sites(expression, &sites)?;
    // Bare literals retain their source type until the key selects an
    // operator class. A predicate supplies its own Boolean context.
    Ok(match site {
        ExpressionSite::IndexPredicate | ExpressionSite::Publication(_) => ty,
        ExpressionSite::IndexKey | ExpressionSite::Statistics(_) => {
            key_expression_type(expression, ty)
        }
    })
}

/// Bare strings and NULL in stored keys have no coercion context.
pub fn unknown_key_literal(expression: &Expr) -> bool {
    matches!(expression, Expr::Literal(value) if crate::type_resolution::unknown_literal_value(value))
}

pub fn key_expression_type(expression: &Expr, ty: Option<ColumnType>) -> Option<ColumnType> {
    if unknown_key_literal(expression) {
        Some(ColumnType::Pseudo(
            crate::ast::ExpressionPseudoType::Unknown,
        ))
    } else {
        ty
    }
}

pub(super) fn plan_index_expression(
    engine: &dyn SchemaExpressionCatalog,
    table: &str,
    expression: &mut Expr,
    predicate: bool,
) -> Result<u32, SQLError> {
    let columns = engine
        .schema_expression_columns(table)?
        .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
    let row_type = crate::FunctionTypeResolver::resolve_type_name(engine, table)?;
    let schema = row_schema(table, &columns, row_type.as_ref())?;
    let planned = engine.plan_schema_expression(expression, &schema)?;
    if !planned.immutable {
        let context = if predicate { "predicate" } else { "expression" };
        return Err(expression_error(
            "42P17",
            format!("functions in index {context} must be marked IMMUTABLE"),
        ));
    }
    *expression = planned.expression;
    Ok(planned.collation)
}

/// A key's explicit COLLATE names the index ordering. It does not change the input collation of a call inside the key expression.
fn index_key_collation(
    catalog: &dyn SchemaExpressionCatalog,
    ty: Option<&ColumnType>,
    natural: u32,
    written: Option<&str>,
    retained: Option<u32>,
) -> Result<u32, SQLError> {
    if let Some(name) = written {
        let select = crate::catalog::collations::expression::select;
        let oid = select(name, None, None, Some(catalog))?;
        return select(name, Some(oid), ty, Some(catalog));
    }
    let oid = retained.unwrap_or(natural);
    if oid == 0 && ty.is_some_and(crate::schema::composites::type_is_collatable) {
        return Err(crate::catalog::collations::indeterminate_error(
            "index expression",
        ));
    }
    Ok(oid)
}

fn expression_error(sqlstate: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message,
    }
}

/// The indexed relation supplies both its column namespace and its actual named row type.
pub fn row_schema(
    table: &str,
    columns: &[crate::ast::ColumnDef],
    row_type: Option<&ColumnType>,
) -> Result<RowSchema, SQLError> {
    let relation = crate::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    row_schema_with_control(
        Some(&relation.name),
        Some(columns),
        row_type,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// Restore analysis keeps the original admitted row layout without resolving a new declaration.
pub fn row_schema_with_control(
    qualifier: Option<&str>,
    columns: Option<&[crate::ast::ColumnDef]>,
    row_type: Option<&ColumnType>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let mut schema = RowSchema::with_column_metadata_with_control(
        qualifier,
        columns
            .into_iter()
            .flatten()
            .map(|column| (column.name.as_str(), Some(&column.ty), column.collation_oid)),
        control,
    )?;
    if columns.is_none() {
        schema = RowSchema::with_open_columns_with_control(&schema, qualifier, control)?;
    }
    if let Some((qualifier, row_type)) = qualifier.zip(row_type) {
        schema = schema.with_relation_row_type_with_control(qualifier, row_type, control)?;
    }
    Ok(schema)
}

pub mod keys;

pub mod names;

pub mod unique;

pub mod options;
pub mod system_columns;
pub mod vectors;

pub mod removal;
pub mod routines;
