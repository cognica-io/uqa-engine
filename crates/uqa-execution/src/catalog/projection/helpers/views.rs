//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live view-schema projection at the catalog adapter boundary.

use crate::catalog::{context::CatalogContext, view::StoredView};
use crate::catalog::{CatalogReadView, RelationNameResolution};
use uqa_sql::ast::{ColumnDef as SQLColumnDef, ColumnType};
use uqa_sql::SQLError;

pub fn view_columns_for(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    view: &StoredView,
) -> Result<Vec<SQLColumnDef>, SQLError> {
    let schema =
        context.stored_view_schema_with_catalog(view, catalog.clone(), resolution.clone())?;
    Ok(view_schema_columns(&schema))
}

pub(crate) fn view_schema_columns(schema: &uqa_sql::RowSchema) -> Vec<SQLColumnDef> {
    schema
        .columns()
        .iter()
        .enumerate()
        .map(|(position, name)| SQLColumnDef {
            collation_oid: schema.column_collation(position),
            ..SQLColumnDef::nullable(
                schema.public_name(position).unwrap_or(name),
                schema
                    .column_type(position)
                    .cloned()
                    .unwrap_or(ColumnType::Text),
            )
        })
        .collect()
}
