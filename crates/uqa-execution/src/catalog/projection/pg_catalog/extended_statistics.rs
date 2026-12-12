//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projection of extended statistics definitions using stored relation and attribute identities.

use super::super::{
    expression_nodes,
    helpers::rows::{catalog_array, catalog_int2vector, int_value, row, str_value},
    schema_object_oid, CatalogRequest,
};
use crate::catalog::{context::CatalogContext, statistics::Source, CatalogReadView};
use uqa_core::{RelationIdentity, Value};
use uqa_sql::{ResultRow, SQLError};

fn source(catalog: &CatalogReadView, oid: u32) -> Result<(RelationIdentity, Source<'_>), SQLError> {
    super::relation_identity_for_oid(catalog, i64::from(oid))?
        .and_then(|name| Source::at(catalog, &name).map(|source| (name, source)))
        .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for relation {oid}")))
}

pub(in crate::catalog::projection) fn rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    request: &CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .statistics_objects
        .iter()
        .map(|(name, definition)| {
            let keys = &definition.keys;
            let expressions = if request.includes("stxexprs") && !keys.expressions.is_empty() {
                let (_, table) = source(catalog, definition.table_oid)?;
                expression_nodes::encode_list(
                    context,
                    catalog,
                    &table.columns()?,
                    keys.expressions.iter(),
                )?
            } else {
                Value::Null
            };
            Ok(row([
                ("oid", int_value(i64::from(definition.oid.get()))),
                ("stxrelid", int_value(i64::from(definition.table_oid))),
                ("stxname", str_value(&name.name)),
                (
                    "stxnamespace",
                    int_value(schema_object_oid(catalog, &name.schema)),
                ),
                ("stxowner", int_value(definition.owner.oid)),
                (
                    "stxkeys",
                    catalog_int2vector(
                        keys.columns
                            .iter()
                            .map(|&n| int_value(i64::from(n)))
                            .collect(),
                        "pg_statistic_ext.stxkeys",
                    )?,
                ),
                (
                    "stxstattarget",
                    definition
                        .target
                        .map_or(Value::Null, |n| int_value(i64::from(n))),
                ),
                (
                    "stxkind",
                    catalog_array(
                        keys.codes()
                            .map(|code| str_value(code.to_string()))
                            .collect(),
                        "pg_statistic_ext.stxkind",
                    )?,
                ),
                ("stxexprs", expressions),
            ]))
        })
        .collect()
}

mod samples;
pub(in crate::catalog::projection) use samples::collected_rows;

fn expression_names(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    keys: &uqa_sql::catalog::statistics::StatisticsKeys,
    definition: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Vec<String>, SQLError> {
    keys.expressions
        .iter()
        .map(|expression| {
            control.check()?;
            let output = super::super::CatalogOutput(*context);
            if uqa_sql::schema::indexes::unknown_key_literal(expression) {
                let sql = uqa_sql::render::expression_sql(expression)?;
                return Ok(if definition { format!("({sql})") } else { sql });
            }
            if definition {
                super::super::helpers::index_definitions::expression_key_definition(
                    Some(&output),
                    catalog,
                    resolution,
                    expression,
                    true,
                )
            } else {
                super::super::view_definition::stored_expression_definition(
                    Some(&output),
                    catalog,
                    resolution,
                    expression,
                    false,
                )
            }
        })
        .collect()
}

pub(crate) fn statistics_value(
    context: &CatalogContext<'_>,
    operation: uqa_sql::catalog::builtin_routines::CatalogScalar,
    arguments: &[Value],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Value, SQLError> {
    use uqa_sql::{
        ast::StatisticsKind,
        catalog::{
            builtin_routines::CatalogScalar, relation_attributes::column_by_number,
            temporary_namespace::is_temporary_schema_name,
        },
        expr::quote_ident,
    };

    let oid = match arguments {
        [Value::Null] => return Ok(Value::Null),
        [Value::Int(oid)] => u32::try_from(*oid).ok(),
        _ => {
            return Err(SQLError::TypeMismatch(
                "statistics object lookup requires an OID".into(),
            ))
        }
    };
    let catalog = context.catalog_read_view();
    let objects = &catalog.snapshot().definitions.statistics_objects;
    let Some((name, object)) = oid.and_then(|oid| objects.by_oid(oid)) else {
        return Ok(Value::Null);
    };
    if operation == CatalogScalar::StatisticsVisible {
        return Ok(Value::Bool(visible(
            context,
            name,
            object.oid.get(),
            control,
        )?));
    }
    let keys = &object.keys;
    let (relation, table) = source(&catalog, object.table_oid)?;
    let columns = table.columns()?;
    let resolution = context
        .session
        .relation_name_resolution_with_control(control)?;
    let expressions = expression_names(
        context,
        &catalog,
        &resolution,
        keys,
        operation != CatalogScalar::StatisticsExpressions,
        control,
    )?;
    if operation == CatalogScalar::StatisticsExpressions {
        return if expressions.is_empty() {
            Ok(Value::Null)
        } else {
            catalog_array(
                expressions.into_iter().map(Value::Str).collect(),
                "statistics expressions",
            )
        };
    }
    let mut components = Vec::with_capacity(keys.columns.len() + expressions.len());
    for &number in &keys.columns {
        let column = column_by_number(&columns, i64::from(number)).ok_or_else(|| {
            SQLError::Internal(format!(
                "cache lookup failed for attribute {number} of relation {}",
                object.table_oid
            ))
        })?;
        components.push(quote_ident(&column.name));
    }
    components.extend(expressions);
    let keys_sql = components.join(", ");
    if operation == CatalogScalar::StatisticsColumns {
        return Ok(Value::Str(keys_sql));
    }
    let namespace = if is_temporary_schema_name(&name.schema) {
        "pg_temp"
    } else {
        &name.schema
    };
    let object_name = format!("{}.{}", quote_ident(namespace), quote_ident(&name.name));
    let selection = if keys.kinds.is_empty() || keys.kinds == StatisticsKind::ALL {
        String::new()
    } else {
        let names = keys
            .kinds
            .iter()
            .map(|kind| kind.name())
            .collect::<Vec<_>>();
        format!(" ({})", names.join(", "))
    };
    let source = super::constraint_definitions::relation_display_name(
        &catalog,
        &resolution,
        &relation.schema,
        &relation.name,
    )?;
    Ok(Value::Str(format!(
        "CREATE STATISTICS {object_name}{selection} ON {keys_sql} FROM {source}"
    )))
}

pub(in crate::catalog::projection) fn visible(
    context: &CatalogContext<'_>,
    name: &RelationIdentity,
    oid: u32,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, SQLError> {
    Ok(super::super::NamespacedObject::Statistics.lookup(
        context,
        std::slice::from_ref(&name.name),
        true,
        control,
    )? == Some(i64::from(oid)))
}
