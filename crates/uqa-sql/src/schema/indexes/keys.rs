//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed index-key preparation and column names assigned at index creation.

use crate::ast::{Expr, GeneratedColumnKind, IndexKey};
use crate::catalog::access_methods::{resolve_index_method, AccessMethod, BTREE, HASH};
use crate::catalog::index::operator_classes::ClassSelection;
use crate::schema::SchemaBindingContext;
use crate::{ast::CreateIndex, ColumnType, SQLError};

pub(crate) const DEFAULT_EXPRESSION_NAME: &str = "expr";

fn key_label(key: &IndexKey) -> String {
    match key {
        IndexKey::Column(column) => column.clone(),
        IndexKey::Expression(expression) => expression_name(expression)
            .map_or_else(|| DEFAULT_EXPRESSION_NAME.into(), |(name, _)| name),
    }
}

pub fn key_names(keys: &[IndexKey]) -> Vec<String> {
    unique_attribute_names(keys.iter().map(key_label))
}

pub(crate) fn unique_attribute_names(labels: impl Iterator<Item = String>) -> Vec<String> {
    let mut names = Vec::with_capacity(labels.size_hint().0);
    for label in labels {
        let mut name = label.clone();
        let mut suffix = 1_u64;
        while names.contains(&name) {
            name = format!("{label}{suffix}");
            suffix += 1;
        }
        names.push(name);
    }
    names
}

fn expression_name(expression: &Expr) -> Option<(String, bool)> {
    match expression {
        Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } => {
            Some((name.to_string(), true))
        }
        Expr::Func {
            binding: Some(binding),
            args,
            ..
        } if binding.dispatch == Some(crate::ast::FunctionDispatch::FieldSelect) => {
            match args.as_slice() {
                [_, Expr::Literal(uqa_core::Value::Str(name))] => Some((name.clone(), true)),
                _ => None,
            }
        }
        Expr::Func { name, .. } => Some((
            crate::parse_regobject_name(name)
                .and_then(|mut names| names.pop())
                .unwrap_or_else(|| name.to_string()),
            true,
        )),
        Expr::Cast { expr, ty, .. } => {
            let inner = expression_name(expr);
            if inner.as_ref().is_some_and(|(_, strong)| *strong) {
                inner
            } else {
                Some((
                    crate::parse_regtype_name(ty)
                        .ok()
                        .flatten()
                        .and_then(|mut name| name.names.pop())
                        .unwrap_or_else(|| ty.clone()),
                    false,
                ))
            }
        }
        Expr::Case { else_branch, .. } => {
            let inner = else_branch.as_deref().and_then(expression_name);
            Some(
                inner
                    .filter(|(_, strong)| *strong)
                    .unwrap_or_else(|| ("case".into(), false)),
            )
        }
        Expr::Array(_) => Some(("array".into(), true)),
        Expr::Row(_) | Expr::CompositeRow { .. } => Some(("row".into(), true)),
        _ => None,
    }
}

pub fn require_column_key<'a>(key: &'a IndexKey, method: &str) -> Result<&'a str, SQLError> {
    key.column().ok_or_else(|| {
        SQLError::Unsupported(format!(
            "expression keys for access method `{method}` are not implemented"
        ))
    })
}

pub fn prepare_index_keys(
    context: &SchemaBindingContext<'_, '_>,
    statement: &mut CreateIndex,
) -> Result<Vec<ColumnType>, SQLError> {
    let expressions = bind_index_keys(context, statement)?;
    let method = resolve_index_method(&statement.access_method)?;
    validate_index_width(statement, method)?;
    let types = finish_index_keys(context, statement, &expressions, method)?;
    super::options::IndexBuilder::for_method(method)?;
    Ok(types)
}

fn bind_index_keys(
    context: &SchemaBindingContext<'_, '_>,
    statement: &mut CreateIndex,
) -> Result<Vec<Option<ColumnType>>, SQLError> {
    statement
        .columns
        .iter_mut()
        .map(|key| {
            let IndexKey::Expression(expression) = key else {
                return Ok(None);
            };
            let ty = super::bind_key_expression(
                context.catalog,
                context.binding,
                &statement.table,
                expression,
                super::ExpressionSite::IndexKey,
            )?;
            if let Some(ty) = ty {
                return Ok(Some(ty));
            }
            **expression = Expr::Cast {
                implicit: true,
                expr: expression.clone(),
                ty: "text".into(),
            };
            Ok(Some(ColumnType::Text))
        })
        .collect()
}

fn finish_index_keys(
    context: &SchemaBindingContext<'_, '_>,
    statement: &mut CreateIndex,
    expressions: &[Option<ColumnType>],
    method: AccessMethod,
) -> Result<Vec<ColumnType>, SQLError> {
    let definitions = context
        .catalog
        .schema_expression_columns(&statement.table)?
        .ok_or_else(|| SQLError::UnknownTable(statement.table.clone()))?;
    let mut types = Vec::with_capacity(statement.columns.len());
    statement.column_order.resize(
        statement.columns.len(),
        crate::ast::IndexColumnOrder::default(),
    );
    for (position, (key, analyzed)) in statement.columns.iter_mut().zip(expressions).enumerate() {
        let order = &mut statement.column_order[position];
        let written = statement
            .key_collations
            .get(position)
            .and_then(Option::as_deref);
        match key {
            IndexKey::Column(name) => {
                let Some(column) = definitions.iter().find(|column| column.name == *name) else {
                    if definitions.is_empty() {
                        types.push(ColumnType::Text);
                        continue;
                    }
                    return Err(SQLError::UnknownColumn(name.clone()));
                };
                let natural = column.collation_oid.unwrap_or_else(|| {
                    u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(
                        &column.ty,
                    ))
                    .expect("type collation OID")
                });
                let selected = super::index_key_collation(
                    context.catalog,
                    Some(&column.ty),
                    natural,
                    written,
                    order.collation_oid,
                )?;
                order.overrides_collation = selected != natural;
                order.collation_oid = order.overrides_collation.then_some(selected);
                types.push(column.ty.clone());
            }
            IndexKey::Expression(expression) => {
                let ty = analyzed.as_ref().expect("analyzed index expression");
                let clause = crate::catalog::collations::expression::take_key_collation(
                    expression,
                    context.catalog,
                    |_| Ok(ty),
                )?;
                let natural = super::plan_index_expression(
                    context.catalog,
                    &statement.table,
                    expression,
                    false,
                )?;
                let ty = ty.clone();
                let selected = super::index_key_collation(
                    context.catalog,
                    Some(&ty),
                    natural,
                    written,
                    clause.or(order.collation_oid),
                )?;
                order.overrides_collation = natural != selected;
                order.collation_oid = Some(selected);
                if let Some(name) = expression_column(expression, &ty, &definitions) {
                    *key = IndexKey::Column(name);
                }
                types.push(ty);
            }
        }
        let selection = if let Some(oid) = order.operator_class_oid {
            ClassSelection::Stored(oid)
        } else if let Some(name) = statement
            .key_operator_classes
            .get(position)
            .and_then(Option::as_deref)
        {
            ClassSelection::Named(name)
        } else {
            ClassSelection::Default
        };
        order.operator_class_oid =
            context
                .catalog
                .bind_index_class(method, &types[position], selection)?;
        let ordering = order.ordering_clause.take();
        if method == HASH {
            if ordering == Some(crate::ast::IndexOrderingClause::Direction) || order.descending {
                return Err(unsupported_attribute(method, "ASC/DESC options"));
            }
            if ordering == Some(crate::ast::IndexOrderingClause::Nulls) || order.nulls_first {
                return Err(unsupported_attribute(method, "NULLS FIRST/LAST options"));
            }
        }
    }
    statement.key_operator_classes.clear();
    validate_index_attributes(statement, &definitions)?;
    Ok(types)
}

pub(in crate::schema) fn expression_column(
    expression: &Expr,
    ty: &ColumnType,
    definitions: &[crate::ast::ColumnDef],
) -> Option<String> {
    match expression {
        Expr::Column(name) => Some(name.to_string()),
        Expr::Cast { expr, .. } => {
            let Expr::Column(name) = expr.as_ref() else {
                return None;
            };
            definitions
                .iter()
                .any(|column| column.name == *name && &column.ty == ty)
                .then(|| name.to_string())
        }
        _ => None,
    }
}

fn validate_index_attributes(
    statement: &CreateIndex,
    definitions: &[crate::ast::ColumnDef],
) -> Result<(), SQLError> {
    // As in `PostgreSQL`, an included column may repeat and may also be a key column.
    for name in &statement.included_columns {
        match definitions.iter().find(|column| column.name == *name) {
            Some(_) => {}
            None if definitions.is_empty() => {}
            None => return Err(SQLError::UnknownColumn(name.clone())),
        }
    }
    for key in &statement.columns {
        match key {
            IndexKey::Column(name) => {
                if let Some(column) = definitions.iter().find(|column| column.name == *name) {
                    reject_virtual_generated_column(column)?;
                }
            }
            IndexKey::Expression(expression) => {
                for column in definitions {
                    if column
                        .generated
                        .as_ref()
                        .is_some_and(|generated| generated.kind == GeneratedColumnKind::Virtual)
                        && crate::schema::dependencies::schema_expr_references_column(
                            expression,
                            &column.name,
                        )
                    {
                        return Err(SQLError::Unsupported(format!(
                            "index expressions cannot use virtual generated column `{}`",
                            column.name
                        )));
                    }
                }
            }
        }
    }
    for name in &statement.included_columns {
        if let Some(column) = definitions.iter().find(|column| column.name == *name) {
            reject_virtual_generated_column(column)?;
        }
    }
    Ok(())
}

fn reject_virtual_generated_column(column: &crate::ast::ColumnDef) -> Result<(), SQLError> {
    if column
        .generated
        .as_ref()
        .is_some_and(|generated| generated.kind == GeneratedColumnKind::Virtual)
    {
        return Err(SQLError::Unsupported(
            "indexes on virtual generated columns are not supported".into(),
        ));
    }
    Ok(())
}

fn validate_index_width(statement: &CreateIndex, method: AccessMethod) -> Result<(), SQLError> {
    if !statement.included_columns.is_empty() && method != BTREE {
        return Err(unsupported_attribute(method, "included columns"));
    }
    if method == HASH && statement.columns.len() > 1 {
        return Err(unsupported_attribute(method, "multicolumn indexes"));
    }
    Ok(())
}

fn unsupported_attribute(method: AccessMethod, feature: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: format!(
            "access method \"{}\" does not support {feature}",
            method.name
        ),
    }
}

/// Restored declarations without retained attribute names use their original key syntax.
pub fn attribute_names(statement: &CreateIndex) -> std::borrow::Cow<'_, [String]> {
    declared_attribute_names(
        &statement.attribute_names,
        &statement.columns,
        &statement.included_columns,
    )
}

pub(crate) fn declared_attribute_names<'a>(
    assigned: &'a [String],
    keys: &[IndexKey],
    included: &[String],
) -> std::borrow::Cow<'a, [String]> {
    if assigned.len() == keys.len() + included.len() {
        return std::borrow::Cow::Borrowed(assigned);
    }
    // Earlier column renames retained only names for plain keys and INCLUDE columns.
    let columns_only = !assigned.is_empty()
        && assigned.len()
            == keys.iter().filter(|key| key.column().is_some()).count() + included.len();
    let mut retained = assigned.iter();
    let mut labels = Vec::with_capacity(keys.len() + included.len());
    for key in keys {
        let name = if columns_only && key.column().is_none() {
            None
        } else {
            retained.next()
        };
        labels.push(name.cloned().unwrap_or_else(|| key_label(key)));
    }
    labels.extend(
        included
            .iter()
            .map(|name| retained.next().unwrap_or(name).clone()),
    );
    std::borrow::Cow::Owned(unique_attribute_names(labels.into_iter()))
}

/// Bind keys and predicates and retain the public attribute names assigned before expression simplification.
pub fn prepare_index_definition(
    catalog: &dyn crate::schema::SchemaExpressionCatalog,
    bindings: &dyn crate::semantics::conflict::InferenceBindingScope,
    c: &mut CreateIndex,
) -> Result<crate::catalog::index::IndexDefinition, SQLError> {
    let key_names = attribute_names(c).into_owned();
    let binding = bindings.binding_scope()?;
    let scope = binding.context();
    let context = SchemaBindingContext {
        catalog,
        binding: &scope,
    };
    let expressions = bind_index_keys(&context, c)?;
    if let Some(predicate) = c.predicate.as_deref_mut() {
        super::bind_index_predicate(catalog, &scope, &c.table, predicate)?;
    }
    let method = resolve_index_method(&c.access_method)?;
    if c.unique {
        super::unique::require_unique_method(method)?;
    }
    validate_index_width(c, method)?;
    if let Some(predicate) = c.predicate.as_deref_mut() {
        super::plan_index_expression(catalog, &c.table, predicate, true)?;
    }
    // DefineIndex parses relation options after the predicate and before ComputeIndexAttrs.
    super::options::validate_method_options(c, method)?;
    let key_types = finish_index_keys(&context, c, &expressions, method)?;
    Ok(crate::catalog::index::IndexDefinition {
        catalog: None,
        relationships: crate::catalog::index::IndexRelationships::default(),
        key_names,
        key_types,
        included_columns: c.included_columns.clone(),
        column_order: c.column_order.clone(),
        predicate: c.predicate.clone(),
        unique: c.unique,
        nulls_not_distinct: c.nulls_not_distinct,
        clustered: false,
        file_node: None,
        state: crate::catalog::index::IndexState::Valid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_selection_names_use_the_selected_attribute_through_casts() {
        let crate::ast::Statement::CreateIndex(statement) =
            crate::compile("CREATE INDEX ix ON t (((ROW(id, 2)).f1), (((ROW(id, 2)).f1)::bigint))")
                .unwrap()
                .remove(0)
        else {
            panic!("index")
        };
        assert_eq!(key_names(&statement.columns), ["f1", "f11"]);
    }

    #[test]
    fn restored_names_follow_expression_and_included_attribute_positions() {
        let crate::Statement::CreateIndex(mut index) =
            crate::compile("CREATE INDEX ix ON t (abs(n), n, abs(m)) INCLUDE (abs)")
                .unwrap()
                .remove(0)
        else {
            panic!("index declaration")
        };
        let names = index.attribute_names.clone();
        assert_eq!(names, ["abs", "n", "abs1", "abs2"]);
        assert!(matches!(
            attribute_names(&index),
            std::borrow::Cow::Borrowed(_)
        ));
        index.attribute_names.clear();
        assert_eq!(attribute_names(&index).as_ref(), names);
        index.attribute_names = vec!["old_n".into(), "old_abs".into()];
        assert_eq!(
            attribute_names(&index).as_ref(),
            ["abs", "old_n", "abs1", "old_abs"]
        );
    }
}
