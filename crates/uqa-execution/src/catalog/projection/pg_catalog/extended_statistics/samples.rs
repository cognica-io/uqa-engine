//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the collected datums under the table owner's access policy.

use super::super::super::{
    helpers::rows::{catalog_array, int_value, row, str_value},
    CatalogOutput,
};
use super::super::statistics::expression_distribution;
use super::{expression_names, source, CatalogContext, CatalogReadView, CatalogRequest, Source};
use crate::catalog::RelationNameResolution;
use uqa_core::{memory::ProductionControl, RelationIdentity, Value};
use uqa_sql::{
    catalog::{
        relation_attributes::column_by_number,
        roles::inquiry::role_name_by_oid,
        row_security::RowSecurityStatus,
        statistics::{data::common::CommonList, StatisticsObject, StatisticsSample},
        VirtualRelation,
    },
    expr::EngineValueCatalog,
    ResultRow, SQLError,
};

pub(in crate::catalog::projection) fn collected_rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    relation: VirtualRelation,
    request: &CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let resources = context.session.catalog_row_resources()?;
    let control = resources.control();
    let mut output = Vec::new();
    for (name, object) in catalog.snapshot().definitions.statistics_objects.iter() {
        control.check()?;
        if relation == VirtualRelation::PgStatisticExtData {
            for (inherited, data) in object.samples.iter() {
                output.push(row([
                    ("stxoid", int_value(i64::from(object.oid.get()))),
                    ("stxdinherit", Value::Bool(inherited)),
                    ("stxdndistinct", data.ndistinct.clone()),
                    ("stxddependencies", data.dependencies.clone()),
                    ("stxdmcv", data.mcv.clone()),
                    ("stxdexpr", data.expressions.clone()),
                ]));
            }
            continue;
        }
        let expr_view = relation == VirtualRelation::PgStatsExtExprs;
        if (expr_view && object.keys.expressions.is_empty())
            || (!expr_view && object.samples.iter().next().is_none())
        {
            continue;
        }
        let (identity, table) = source(catalog, object.table_oid)?;
        if !allowed(context, catalog, &identity, table, &control)? {
            continue;
        }
        let base = row([
            ("schemaname", str_value(&identity.schema)),
            ("tablename", str_value(&identity.name)),
            ("statistics_schemaname", str_value(&name.schema)),
            ("statistics_name", str_value(&name.name)),
            (
                "statistics_owner",
                str_value(role_name_by_oid(
                    &catalog.snapshot().definitions.roles,
                    object.owner.oid,
                )),
            ),
        ]);
        let names = expression_names(context, catalog, resolution, &object.keys, false, &control)?;
        if expr_view {
            expression_rows(&mut output, &base, object, &names)?;
        } else {
            let columns = table.columns()?;
            let mut relation = base;
            let attributes = object
                .keys
                .columns
                .iter()
                .map(|&n| {
                    let column = column_by_number(&columns, i64::from(n))
                        .ok_or_else(|| SQLError::Internal("missing statistics key".into()))?;
                    Ok(str_value(&column.name))
                })
                .collect::<Result<Vec<_>, SQLError>>()?;
            relation.extend(row([
                (
                    "attnames",
                    optional_array(attributes, "pg_stats_ext.attnames")?,
                ),
                (
                    "exprs",
                    optional_array(
                        names.into_iter().map(Value::Str).collect(),
                        "pg_stats_ext.exprs",
                    )?,
                ),
                (
                    "kinds",
                    catalog_array(
                        object
                            .keys
                            .codes()
                            .map(|c| str_value(c.to_string()))
                            .collect(),
                        "pg_stats_ext.kinds",
                    )?,
                ),
            ]));
            for (inherited, data) in object.samples.iter() {
                let mut result = relation.clone();
                result.extend(row([
                    ("inherited", Value::Bool(inherited)),
                    ("n_distinct", data.ndistinct.clone()),
                    ("dependencies", data.dependencies.clone()),
                ]));
                project_common(context, request, &mut result, data, control)?;
                output.push(result);
            }
        }
    }
    Ok(output)
}

fn optional_array(values: Vec<Value>, label: &str) -> Result<Value, SQLError> {
    if values.is_empty() {
        Ok(Value::Null)
    } else {
        catalog_array(values, label)
    }
}

fn allowed(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    identity: &RelationIdentity,
    table: Source<'_>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let role = context.current_role();
    let owner = match table {
        Source::Table(table) => {
            if matches!(
                catalog.table_row_security(table, &role, control)?,
                RowSecurityStatus::Enforced { .. }
            ) {
                return Ok(false);
            }
            table.security.role_owner
        }
        Source::Materialized(view) => view.security.role_owner,
        Source::Foreign(_) => {
            catalog
                .snapshot()
                .definitions
                .foreign_table_security
                .get(identity)
                .ok_or_else(|| SQLError::Internal("missing foreign table privileges".into()))?
                .role_owner
        }
    };
    Ok(catalog.role_is_enabled_for(&role, &owner))
}

fn expression_rows(
    output: &mut Vec<ResultRow>,
    base: &ResultRow,
    object: &StatisticsObject,
    names: &[String],
) -> Result<(), SQLError> {
    let mut append =
        |inherited: Option<bool>, sample: Option<&StatisticsSample>| -> Result<(), SQLError> {
            for (index, name) in names.iter().enumerate() {
                let item = match sample.map(|sample| &sample.expressions) {
                    None => None,
                    Some(Value::Array(rows)) => {
                        Some(rows.elements().get(index).ok_or_else(|| {
                            SQLError::Internal("missing expression statistics".into())
                        })?)
                    }
                    _ => return Err(SQLError::Internal("invalid expression statistics".into())),
                };
                let mut result = base.clone();
                result.extend(row([
                    ("expr", str_value(name)),
                    ("inherited", inherited.map_or(Value::Null, Value::Bool)),
                ]));
                result.extend(expression_distribution(item)?);
                output.push(result);
            }
            Ok(())
        };
    if object.samples.iter().next().is_none() {
        return append(None, None);
    }
    for (inherited, data) in object.samples.iter() {
        append(Some(inherited), Some(data))?;
    }
    Ok(())
}

fn project_common(
    context: &CatalogContext<'_>,
    request: &CatalogRequest,
    result: &mut ResultRow,
    data: &StatisticsSample,
    control: ProductionControl<'_>,
) -> Result<(), SQLError> {
    let names = [
        "most_common_vals",
        "most_common_val_nulls",
        "most_common_freqs",
        "most_common_base_freqs",
    ];
    let mut arrays = names.map(|_| Vec::new());
    if let Value::Bytes(bytes) = &data.mcv {
        if names.iter().any(|name| request.includes(name)) {
            let output = CatalogOutput(*context);
            let catalog = EngineValueCatalog(&output);
            let list = CommonList::read(bytes, Some(&catalog), control)?;
            for index in 0..list.len() {
                let item = list.projected_item(index, Some(&catalog), control)?;
                let (values, _memory) = item.into_parts();
                for (values, value) in arrays.iter_mut().zip(values) {
                    values.push(value);
                }
            }
        }
    }
    for (name, values) in names.into_iter().zip(arrays) {
        result.insert(name.to_owned(), optional_array(values, name)?);
    }
    Ok(())
}
