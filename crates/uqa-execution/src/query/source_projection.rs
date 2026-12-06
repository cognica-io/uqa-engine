//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply the durable input shape of stored table references to current table scans.

use crate::{ColumnSelection, PhysicalOperator};
use uqa_sql::SQLError;

pub use uqa_sql::semantics::bound_source_column_names;

pub fn bound_source_operator<'a>(
    operator: Box<dyn PhysicalOperator + 'a>,
    bound: Option<&[String]>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let Some(bound) = bound else {
        return Ok(operator);
    };
    if operator.schema() == bound {
        return Ok(operator);
    }
    let mapping = bound
        .iter()
        .map(|name| {
            let position = operator
                .schema()
                .iter()
                .position(|column| column == name)
                .ok_or_else(|| SQLError::UnknownColumn(name.clone()))?;
            Ok((
                name.clone(),
                operator.row_schema().identities()[position].clone(),
                position,
            ))
        })
        .collect::<Result<Vec<_>, SQLError>>()?;
    Ok(Box::new(ColumnSelection::with_identities(
        operator, mapping,
    )))
}

use uqa_sql::plan::source_projection::ColumnPrune;

mod catalog_filters;

fn source_column_requested(column: &str, qualifier: &str, prune: Option<&ColumnPrune>) -> bool {
    qualifier.is_empty()
        || prune
            .and_then(|prune| prune.get(qualifier))
            .is_none_or(|wanted| wanted.contains(column))
}

pub(crate) fn catalog_request(
    source_columns: &[String],
    aliases: &[String],
    qualifier: &str,
    prune: Option<&ColumnPrune>,
    filters: Option<&uqa_sql::plan::source_projection::QualifierFilters>,
) -> crate::catalog::projection::CatalogRequest {
    let mut request = crate::catalog::projection::CatalogRequest::columns(
        source_columns
            .iter()
            .enumerate()
            .filter(|(index, source)| {
                let column = aliases.get(*index).map_or(source.as_str(), String::as_str);
                source_column_requested(column, qualifier, prune)
            })
            .map(|(_, source)| source.clone()),
    );
    if let Some(filters) = filters.and_then(|filters| filters.get(qualifier)) {
        for filter in filters {
            catalog_filters::add_name_bounds(
                &mut request,
                source_columns,
                aliases,
                qualifier,
                filter,
            );
        }
    }
    request
}

pub fn qualify_source_operator_with_columns<'a>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    source_columns: &[String],
    qualifier: &str,
    prune: Option<&ColumnPrune>,
    aliases: &[String],
    rebind_lock_origins: bool,
) -> Box<dyn crate::PhysicalOperator + 'a> {
    qualify_source_with_control(
        operator,
        Some(source_columns),
        qualifier,
        prune,
        aliases,
        rebind_lock_origins,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary source qualification")
}

pub(crate) fn qualify_source_with_control<'a>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    source_columns: Option<&[String]>,
    qualifier: &str,
    prune: Option<&ColumnPrune>,
    aliases: &[String],
    rebind_lock_origins: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    let wanted = wanted_source_columns(prune, qualifier);
    ColumnSelection::with_source_projection_with_control(
        operator,
        source_columns,
        qualifier,
        aliases,
        wanted,
        rebind_lock_origins,
        control,
    )
}

pub(super) fn wanted_source_columns<'a>(
    prune: Option<&'a ColumnPrune>,
    qualifier: &str,
) -> Option<&'a uqa_sql::plan::source_projection::SourceProjection> {
    prune
        .filter(|_| !qualifier.is_empty())
        .and_then(|prune| prune.get(qualifier))
}

pub use uqa_sql::semantics::join_alias_columns;

pub fn alias_join_operator<'a>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    alias: Option<&str>,
    column_aliases: &[String],
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    alias_join_operator_with_control(
        operator,
        false,
        alias,
        column_aliases,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub(crate) fn alias_join_operator_with_control<'a>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    comma: bool,
    alias: Option<&str>,
    column_aliases: &[String],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    crate::physical::construction::OperatorBuild::build(operator, |owner| {
        control.check()?;
        if !comma {
            owner.attach(|input| crate::JoinOutput::qualify_system_columns(input, control))?;
        }
        let Some(alias) = alias else {
            if column_aliases.is_empty() {
                return Ok(());
            }
            return Err(SQLError::Internal(
                "JOIN column aliases exist without a relation alias".into(),
            ));
        };
        owner.attach(|input| {
            ColumnSelection::with_join_alias_with_control(input, alias, column_aliases, control)
        })
    })
}

#[cfg(test)]
mod tests;
