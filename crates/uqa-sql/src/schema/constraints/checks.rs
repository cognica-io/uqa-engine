//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! CHECK analysis keeps the declaring relation's actual row namespace and type.

use crate::{
    ast::{ColumnDef, Expr},
    schema::{columns::SystemAttribute, SchemaBindingContext},
    ColumnType, RowSchema, SQLError,
};
use uqa_core::Value;

/// A CHECK sees user columns, its named whole row and the relation OID; system attributes are not ordinary declaration columns.
pub fn check_row_schema(
    qualifier: &str,
    columns: &[ColumnDef],
    row_type: &ColumnType,
) -> Result<RowSchema, SQLError> {
    check_row_schema_with_control(
        qualifier,
        columns,
        Some(row_type),
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// Retain the same CHECK row namespace under the caller's original allocation and cancellation owners.
pub fn check_row_schema_with_control(
    qualifier: &str,
    columns: &[ColumnDef],
    row_type: Option<&ColumnType>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    predicate_row_schema(
        qualifier,
        columns,
        row_type.map(PredicateRow::Relation),
        &SystemAttribute::CHECK_ATTRIBUTES,
        control,
    )
}

/// An event alias retains the row's composite identity but hides its catalog name.
pub(crate) enum PredicateRow<'a> {
    Relation(&'a ColumnType),
    Alias(&'a ColumnType),
}

pub(crate) fn predicate_row_schema(
    qualifier: &str,
    columns: &[ColumnDef],
    row_type: Option<PredicateRow<'_>>,
    attributes: &[SystemAttribute],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let mut schema = RowSchema::with_column_metadata_with_control(
        Some(qualifier),
        columns
            .iter()
            .map(|column| (column.name.as_str(), Some(&column.ty), column.collation_oid)),
        control,
    )?;
    if let Some(row_type) = row_type {
        schema = match row_type {
            PredicateRow::Relation(ty) => {
                schema.with_relation_row_type_with_control(qualifier, ty, control)?
            }
            PredicateRow::Alias(ty) => {
                schema.with_source_type_with_control(qualifier, ty, control)?
            }
        };
    }
    schema.add_virtual_columns_with_control(
        attributes.iter().flat_map(|attribute| {
            [None, Some(qualifier)]
                .map(|range| (range, attribute.name(), Some(attribute.column_type())))
        }),
        control,
    )
}

pub fn validate_check_expression(
    context: &SchemaBindingContext<'_, '_>,
    table: &str,
    qualifier: &str,
    columns: &[ColumnDef],
    expression: &mut Expr,
) -> Result<(), SQLError> {
    let row_type = crate::FunctionTypeResolver::resolve_type_name(context.catalog, table)?
        .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
    validate_check_expression_with_type(context, table, qualifier, columns, &row_type, expression)
}

/// Rebind retained calls in the same named row scope used for CHECK analysis, including tableoid and the actual composite identity.
pub fn bind_stored_check_expression(
    context: &SchemaBindingContext<'_, '_>,
    table: &str,
    qualifier: &str,
    columns: &[ColumnDef],
    expression: &mut Expr,
) -> Result<bool, SQLError> {
    crate::binding::stored_routines::StoredCallOrigin::Definition
        .bind_check_expression(context, table, qualifier, columns, expression)
}

impl crate::binding::stored_routines::StoredCallOrigin {
    pub(in crate::schema) fn bind_check_expression(
        self,
        context: &SchemaBindingContext<'_, '_>,
        table: &str,
        qualifier: &str,
        columns: &[ColumnDef],
        expression: &mut Expr,
    ) -> Result<bool, SQLError> {
        let row_type = crate::FunctionTypeResolver::resolve_type_name(context.catalog, table)?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        let relation =
            crate::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        let schema = check_row_schema(&relation.name, columns, &row_type)?;
        let typed = super::super::expressions::bind_relation_row_references(
            expression,
            table,
            qualifier,
            &relation.name,
            columns,
        )?;
        self.bind_schema_expression(context, expression, typed, &schema)
    }
}

/// Analyze CHECKs against the actual declared row type, using the same SQL boundary for CREATE and ALTER.
pub fn validate_check_expression_with_type(
    context: &SchemaBindingContext<'_, '_>,
    table: &str,
    qualifier: &str,
    columns: &[ColumnDef],
    row_type: &ColumnType,
    expression: &mut Expr,
) -> Result<(), SQLError> {
    let relation = crate::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let schema = check_row_schema(&relation.name, columns, row_type)?;
    bind_table_predicate(
        context,
        &relation,
        (table, qualifier),
        columns,
        expression,
        &schema,
        TablePredicate::Check,
    )?;
    crate::schema::check_inheritance::remove_identity_casts(expression, columns)
}

enum TablePredicate {
    Check,
    Policy,
}

/// The declaring row supplies both the whole-row composite and the system columns visible to policy and statistics expressions.
pub fn row_policy_schema_with_control(
    qualifier: &str,
    columns: &[ColumnDef],
    row_type: Option<&ColumnType>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    predicate_row_schema(
        qualifier,
        columns,
        row_type.map(PredicateRow::Relation),
        &SystemAttribute::ROW_ATTRIBUTES,
        control,
    )
}

/// Bind a policy predicate to the declaring table. Subqueries establish an independent SQL scope.
pub fn bind_row_policy(
    context: &SchemaBindingContext<'_, '_>,
    relation: &crate::RelationIdentity,
    columns: &[ColumnDef],
    expression: &mut Expr,
) -> Result<(), SQLError> {
    let table = relation.qualified_name();
    let row_type = crate::FunctionTypeResolver::resolve_type_name(context.catalog, &table)?
        .ok_or_else(|| SQLError::UnknownTable(table.clone()))?;
    let scope = row_policy_schema_with_control(
        &relation.name,
        columns,
        Some(&row_type),
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    bind_table_predicate(
        context,
        relation,
        (&table, &relation.name),
        columns,
        expression,
        &scope,
        TablePredicate::Policy,
    )
}

fn bind_table_predicate(
    context: &SchemaBindingContext<'_, '_>,
    relation: &crate::RelationIdentity,
    (table, qualifier): (&str, &str),
    columns: &[ColumnDef],
    expression: &mut Expr,
    schema: &RowSchema,
    kind: TablePredicate,
) -> Result<(), SQLError> {
    *expression = super::super::expressions::bind_relation_row_references(
        expression,
        table,
        qualifier,
        &relation.name,
        columns,
    )?;
    bind_whole_row_fields(expression, schema)?;
    let original = crate::plan::ExpressionPlan::lower(expression.clone());
    let mut plan = original.clone();
    let (construct, ty) = match kind {
        TablePredicate::Check => (
            "CHECK",
            crate::binding::analyze_table_check(
                context.catalog,
                &mut plan,
                schema,
                context.binding,
            )?,
        ),
        TablePredicate::Policy => (
            "POLICY",
            crate::binding::analyze_row_policy(
                context.catalog,
                &mut plan,
                schema,
                context.binding,
            )?,
        ),
    };
    let sites = crate::binding::syntax_sites::expression_syntax_sites(&original, &plan)?;
    crate::catalog::stored_ast::bind_stored_expression_sites(expression, &sites)?;
    require_boolean(context.catalog, expression, ty.as_ref(), construct)?;
    use crate::schema::dependencies::oid_alias::StoredExpressionScope;
    let scope = match kind {
        TablePredicate::Check => StoredExpressionScope::ScalarDeclaration,
        TablePredicate::Policy => StoredExpressionScope::QueryPredicate,
    };
    crate::binding::stored_routines::StoredCallOrigin::Definition.bind_expression_in_scope(
        context,
        expression,
        expression.clone(),
        schema,
        scope,
    )?;
    if matches!(kind, TablePredicate::Check) {
        crate::schema::generated::bind_schema_column_references(expression, &relation.name);
    }
    Ok(())
}

/// Selecting a field of the declaring row denotes that column, not a dependency on every field of a composite value.
fn bind_whole_row_fields(expression: &mut Expr, schema: &RowSchema) -> Result<(), SQLError> {
    crate::catalog::stored_ast::visit_stored_expression(expression, &mut |node| {
        let Expr::Func {
            binding: Some(binding),
            args,
            ..
        } = node
        else {
            return Ok(());
        };
        if binding.dispatch != Some(crate::ast::FunctionDispatch::FieldSelect) {
            return Ok(());
        }
        if let [Expr::QualifiedStar(qualifier), Expr::Literal(Value::Str(column))] = args.as_slice()
        {
            if schema.has_qualifier(qualifier) {
                *node = Expr::QualifiedColumn {
                    qualifier: qualifier.to_string(),
                    column: column.clone().into(),
                };
            }
        }
        Ok(())
    })
}

pub(crate) fn require_boolean(
    catalog: &dyn crate::FunctionTypeResolver,
    expression: &mut Expr,
    ty: Option<&ColumnType>,
    construct: &str,
) -> Result<(), SQLError> {
    if let Some(mut ty) = ty {
        while let ColumnType::Domain { base, .. } = ty {
            ty = base;
        }
        if *ty != ColumnType::Boolean {
            return Err(SQLError::Routine {
                sqlstate: "42804".into(),
                message: format!(
                    "argument of {construct} must be type boolean, not type {}",
                    ty.regtype_name()
                ),
            });
        }
    } else if matches!(expression, Expr::Literal(Value::Null | Value::Str(_))) {
        crate::catalog::stored_ast::read_unknown_stored_literal(
            crate::FunctionTypeResolver::enum_labels(catalog),
            crate::FunctionTypeResolver::catalog_input_functions(catalog),
            expression,
            &ColumnType::Boolean,
            false,
        )?;
    } else {
        *expression = Expr::Cast {
            implicit: true,
            expr: Box::new(expression.clone()),
            ty: "boolean".into(),
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests;
