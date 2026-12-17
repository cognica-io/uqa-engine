//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index catalog decoding and definition rendering.

use super::super::pg_catalog::CatalogIndexRelation;
use uqa_sql::{expr::quote_ident, SQLError};

pub fn index_columns(columns_json: &str) -> Result<Vec<uqa_sql::ast::IndexKey>, SQLError> {
    uqa_sql::ast::IndexKey::read_stored_uncontrolled(columns_json)
        .map_err(|err| SQLError::Internal(format!("decode index column catalog: {err}")))
}

pub fn indexdef(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &crate::catalog::CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    index: &CatalogIndexRelation,
    table: &str,
    pretty: bool,
) -> Result<String, SQLError> {
    let method = if index.index_type.is_empty() {
        uqa_sql::catalog::access_methods::BTREE.name
    } else {
        &index.index_type
    };
    let unique = if index.definition.unique {
        "UNIQUE "
    } else {
        ""
    };
    let columns = index
        .columns
        .iter()
        .enumerate()
        .map(|(position, column)| {
            let mut column = index_key_definition(output, catalog, resolution, column, pretty)?;
            let order = index
                .definition
                .column_order
                .get(position)
                .copied()
                .unwrap_or_default();
            if let Some(oid) = order.collation_oid.filter(|_| order.overrides_collation) {
                let name = crate::catalog::projection::regtypes::format_expression_collation(
                    catalog, resolution, oid,
                )
                .ok_or_else(|| uqa_sql::catalog::collations::missing_error(oid))?;
                column.push_str(" COLLATE ");
                column.push_str(&name);
            }
            if let Some(oid) = order.operator_class_oid {
                if let Some(name) = crate::catalog::index_support::index_class_name(
                    catalog,
                    resolution,
                    index.definition.key_types.get(position),
                    oid,
                )? {
                    column.push(' ');
                    column.push_str(&name);
                }
            }
            if order.descending {
                column.push_str(" DESC");
            }
            if order.nulls_first != order.descending {
                column.push_str(if order.nulls_first {
                    " NULLS FIRST"
                } else {
                    " NULLS LAST"
                });
            }
            Ok(column)
        })
        .collect::<Result<Vec<_>, SQLError>>()?
        .join(", ");
    let mut sql = format!(
        "CREATE {unique}INDEX {} ON {table} USING {method} ({columns})",
        quote_ident(&index.relation.name)
    );
    if !index.definition.included_columns.is_empty() {
        sql.push_str(" INCLUDE (");
        sql.push_str(
            &index
                .definition
                .included_columns
                .iter()
                .map(|column| quote_ident(column))
                .collect::<Vec<_>>()
                .join(", "),
        );
        sql.push(')');
    }
    if index.definition.nulls_not_distinct {
        sql.push_str(" NULLS NOT DISTINCT");
    }
    if let Some(predicate) = index.definition.predicate.as_deref() {
        let predicate = super::super::view_definition::stored_expression_definition(
            output, catalog, resolution, predicate, pretty,
        )?;
        sql.push_str(" WHERE ");
        sql.push_str(&predicate);
    }
    Ok(sql)
}

pub fn index_key_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &crate::catalog::CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    key: &uqa_sql::ast::IndexKey,
    pretty: bool,
) -> Result<String, SQLError> {
    match key {
        uqa_sql::ast::IndexKey::Column(name) => Ok(quote_ident(name)),
        uqa_sql::ast::IndexKey::Expression(expression) => {
            expression_key_definition(output, catalog, resolution, expression, pretty)
        }
    }
}

pub(in crate::catalog::projection) fn expression_key_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &crate::catalog::CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    expression: &uqa_sql::ast::Expr,
    pretty: bool,
) -> Result<String, SQLError> {
    let sql = super::super::view_definition::stored_expression_definition(
        output, catalog, resolution, expression, pretty,
    )?;
    if super::super::view_definition::stored_expression_prints_as_call(expression) {
        Ok(sql)
    } else {
        Ok(format!("({sql})"))
    }
}
