//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! COPY stream envelope validation and relation-column binding.
use super::{CopyDirection, CopyEndpoint, CopyStatement};
use crate::catalog::resolution::RelationKind;
use crate::{assignment::columns::ColumnCatalogError, ast::ColumnDef, SQLError};
use std::collections::BTreeSet;
/// Metadata from the relation generation selected before COPY column validation.
pub trait CopyRelation {
    fn columns(&self) -> Vec<ColumnDef>;
    fn is_partitioned(&self) -> bool;
    /// SQL relation identity when the catalog assigns public OIDs.
    fn relation_oid(&self) -> Option<u32> {
        None
    }
}
pub trait CopyCatalog {
    fn resolve_relation_kind(&self, name: &str)
        -> Result<Option<(String, RelationKind)>, SQLError>;
    fn table(&self, name: &str) -> Result<Option<Box<dyn CopyRelation + '_>>, ColumnCatalogError>;
}
pub fn validate_stream(copy: &CopyStatement, direction: CopyDirection) -> Result<(), SQLError> {
    ensure_copy_direction(copy, direction)?;
    ensure_stdio_endpoint(copy)
}
pub fn relation_columns(
    catalog: &dyn CopyCatalog,
    relation: &str,
    display_name: &str,
    requested: &[String],
    reject_partitioned_output: bool,
) -> Result<(String, Vec<String>), SQLError> {
    let bound = bind_relation(
        catalog,
        relation,
        display_name,
        requested,
        reject_partitioned_output,
    )?;
    Ok((bound.name, bound.columns))
}

pub struct BoundCopyRelation {
    pub name: String,
    pub oid: Option<u32>,
    pub columns: Vec<String>,
    pub types: Vec<crate::ColumnType>,
}

pub fn bind_relation(
    catalog: &dyn CopyCatalog,
    relation: &str,
    display_name: &str,
    requested: &[String],
    reject_partitioned_output: bool,
) -> Result<BoundCopyRelation, SQLError> {
    let canonical = match catalog.resolve_relation_kind(relation)? {
        Some((canonical, RelationKind::Table)) => canonical,
        Some(_) | None => return Err(SQLError::UnknownTable(relation.to_string())),
    };
    let table = catalog
        .table(&canonical)
        .map_err(|error| SQLError::Internal(format!("read COPY relation `{canonical}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(relation.to_string()))?;
    let definitions = table.columns();
    let (columns, types) = if requested.is_empty() {
        definitions
            .into_iter()
            .filter(|column| column.generated.is_none())
            .map(|column| (column.name, column.ty))
            .unzip()
    } else {
        let mut seen = BTreeSet::new();
        let mut columns = Vec::with_capacity(requested.len());
        for requested in requested {
            if !seen.insert(requested.clone()) {
                return Err(SQLError::Routine {
                    sqlstate: "42701".into(),
                    message: format!("column \"{requested}\" specified more than once"),
                });
            }
            let Some(column) = definitions.iter().find(|column| column.name == *requested) else {
                return Err(SQLError::Routine {
                    sqlstate: "42703".into(),
                    message: format!(
                        "column \"{requested}\" of relation \"{display_name}\" does not exist"
                    ),
                });
            };
            if column.generated.is_some() {
                return Err(SQLError::Diagnostic {
                    sqlstate: "42P10".into(),
                    message: format!("column \"{requested}\" is a generated column"),
                    detail: Some("Generated columns cannot be used in COPY.".into()),
                    hint: None,
                });
            }
            columns.push((requested.clone(), column.ty.clone()));
        }
        columns.into_iter().unzip()
    };
    if reject_partitioned_output && table.is_partitioned() {
        return Err(SQLError::Diagnostic {
            sqlstate: "42809".into(),
            message: format!("cannot copy from partitioned table \"{display_name}\""),
            detail: None,
            hint: Some("Try the COPY (SELECT ...) TO variant.".into()),
        });
    }
    Ok(BoundCopyRelation {
        name: canonical,
        oid: table.relation_oid(),
        columns,
        types,
    })
}
fn ensure_copy_direction(copy: &CopyStatement, expected: CopyDirection) -> Result<(), SQLError> {
    if copy.direction == expected {
        return Ok(());
    }
    let expected = match expected {
        CopyDirection::From => "FROM STDIN",
        CopyDirection::To => "TO STDOUT",
    };
    Err(SQLError::Routine {
        sqlstate: "42601".into(),
        message: format!("COPY stream API requires COPY {expected}"),
    })
}

fn ensure_stdio_endpoint(copy: &CopyStatement) -> Result<(), SQLError> {
    match &copy.endpoint {
        CopyEndpoint::Stdio => Ok(()),
        CopyEndpoint::File(_) => Err(SQLError::Unsupported(
            "server-side COPY files are not available through the embedded stream API".into(),
        )),
        CopyEndpoint::Program(_) => Err(SQLError::Unsupported(
            "COPY PROGRAM is not available through the embedded stream API".into(),
        )),
    }
}

/// A condition bound in the target namespace, before the stream is opened.
pub struct CopyCondition {
    pub schema: crate::RowSchema,
    pub expression: crate::ScalarExpr,
}

pub fn bind_condition(
    context: &crate::schema::SchemaBindingContext<'_, '_>,
    table: &str,
    qualifier: &str,
    condition: &super::CopyFilter,
) -> Result<CopyCondition, SQLError> {
    use crate::{schema::expressions, ScalarExpr};
    let columns = context
        .catalog
        .schema_expression_columns(table)?
        .ok_or_else(|| SQLError::UnknownTable(table.to_owned()))?;
    let schema = crate::semantics::mutation_clause_schema(
        &expressions::row_schema(&columns),
        qualifier,
        None,
    );
    let mut analyzed = expressions::analyze_stored_expression(
        context,
        &condition.expression,
        &schema,
        Some(crate::binding::SchemaExpressionKind::CopyWhere),
    )
    .map_err(|error| error.at_position(condition.position))?;
    crate::schema::constraints::require_boolean(
        context.catalog,
        &mut analyzed.expression,
        analyzed.ty.as_ref(),
        "WHERE",
    )
    .map_err(|error| error.at_position(condition.position))?;
    // Generated attributes do not exist until after the filter. A whole-row
    // reference depends on all attributes, including virtual ones.
    let mut first = None;
    analyzed.scalar.visit(&mut |node| {
        let index = if crate::type_resolution::field_selection::whole_row_qualifier(node, &schema)
            .is_some()
        {
            columns.iter().position(|column| column.generated.is_some())
        } else {
            match node {
                ScalarExpr::Column(name) => schema.column_slot(name),
                ScalarExpr::QualifiedColumn { qualifier, column } => {
                    schema.qualified_slot(qualifier, column)
                }
                _ => None,
            }
        };
        if let Some(i) = index.filter(|&i| {
            columns
                .get(i)
                .is_some_and(|column| column.generated.is_some())
        }) {
            first = Some(first.map_or(i, |previous: usize| previous.min(i)));
        }
    });
    if let Some(i) = first {
        return Err(SQLError::Diagnostic {
            sqlstate: "42P10".into(),
            message: "generated columns are not supported in COPY FROM WHERE conditions".into(),
            detail: Some(format!(
                "Column \"{}\" is a generated column.",
                columns[i].name
            )),
            hint: None,
        });
    }
    let expression = if analyzed.ty.is_some() {
        analyzed.scalar
    } else {
        crate::plan::ExpressionPlan::lower(analyzed.expression).scalar
    };
    Ok(CopyCondition { schema, expression })
}
