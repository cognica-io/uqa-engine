//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! CREATE STATISTICS transforms expression keys before checking existence. Bare names and
//! statistics kinds are checked only when a new object will actually be defined.

use super::{
    columns::is_system_column,
    constraints::check_references,
    indexes::{bind_key_expression, keys, names, ExpressionSite},
    SchemaBindingContext,
};
use crate::{
    ast::{ColumnDef, GeneratedColumnKind, IndexKey, StatisticsKind, StatisticsSelection},
    catalog::statistics::StatisticsKeys,
    SQLError, SQLNotice,
};

/// `PostgreSQL` uses `STATS_MAX_DIMENSIONS` and `MAX_STATISTICS_TARGET` for these limits.
pub const MAX_DIMENSIONS: usize = 8;
pub const MAX_TARGET: i16 = 10_000;

pub fn target(value: Option<i32>) -> Result<(Option<i16>, Option<SQLNotice>), SQLError> {
    let Some(value) = value.filter(|&n| n != -1) else {
        return Ok((None, None));
    };
    if value < 0 {
        return Err(error(
            "22023",
            format!("statistics target {value} is too low"),
        ));
    }
    Ok(match i16::try_from(value) {
        Ok(n) if n <= MAX_TARGET => (Some(n), None),
        _ => (
            Some(MAX_TARGET),
            Some(
                SQLNotice::warning(format!("lowering statistics target to {MAX_TARGET}"))
                    .with_sqlstate("22023"),
            ),
        ),
    })
}

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}

pub fn automatic_name(
    table: &str,
    fields: &[IndexKey],
    available: impl FnMut(&str) -> Result<bool, SQLError>,
) -> Result<String, SQLError> {
    let component = fields
        .iter()
        .map(|key| key.column().unwrap_or(keys::DEFAULT_EXPRESSION_NAME))
        .collect::<Vec<_>>()
        .join("_");
    names::allocate_object_name(table, &component, "stat", available)
}

pub struct BoundStatisticsKeys(Vec<IndexKey>);

impl BoundStatisticsKeys {
    pub fn bind(
        context: &SchemaBindingContext<'_, '_>,
        table: &str,
        columns: &[ColumnDef],
        mut fields: Vec<IndexKey>,
    ) -> Result<Self, SQLError> {
        for key in &mut fields {
            let IndexKey::Expression(expression) = key else {
                continue;
            };
            if let Some(ty) = bind_key_expression(
                context.catalog,
                context.binding,
                table,
                expression,
                ExpressionSite::Statistics(columns),
            )? {
                if let Some(name) = keys::expression_column(expression, &ty, columns) {
                    *key = IndexKey::Column(name);
                }
            }
        }
        Ok(Self(fields))
    }

    pub fn define(
        self,
        columns: &[ColumnDef],
        selection: &StatisticsSelection,
    ) -> Result<StatisticsKeys, SQLError> {
        if self.0.len() > MAX_DIMENSIONS {
            return Err(error(
                "54011",
                format!("cannot have more than {MAX_DIMENSIONS} columns in statistics"),
            ));
        }
        let mut numbers = Vec::new();
        let mut expressions = Vec::new();
        for key in self.0 {
            match key {
                IndexKey::Column(name) => numbers.push(attribute(columns, &name)?),
                IndexKey::Expression(expr) => {
                    validate_expression(columns, &expr)?;
                    expressions.push(*expr);
                }
            }
        }
        let single = numbers.len() + expressions.len() == 1;
        if single
            && !expressions.is_empty()
            && !matches!(selection, StatisticsSelection::Kinds(k) if k.is_empty())
        {
            return Err(SQLError::Unsupported("when building statistics on a single expression, statistics kinds may not be specified".into()));
        }
        let requested = match selection {
            StatisticsSelection::Kinds(requested) => requested,
            StatisticsSelection::Unrecognized(kind) => {
                return Err(error(
                    "42601",
                    format!("unrecognized statistics kind \"{kind}\""),
                ))
            }
        };
        if single && !numbers.is_empty() {
            return Err(error(
                "42P17",
                "extended statistics require at least 2 columns",
            ));
        }
        numbers.sort_unstable();
        if numbers.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(error(
                "42701",
                "duplicate column name in statistics definition",
            ));
        }
        if expressions
            .iter()
            .enumerate()
            .any(|(i, expression)| expressions[..i].contains(expression))
        {
            return Err(error(
                "42701",
                "duplicate expression in statistics definition",
            ));
        }
        let kinds = StatisticsKind::ALL
            .into_iter()
            .filter(|kind| !single && (requested.is_empty() || requested.contains(kind)))
            .collect();
        Ok(StatisticsKeys {
            columns: numbers,
            expressions,
            kinds,
        })
    }
}

fn validate_expression(columns: &[ColumnDef], expr: &crate::ast::Expr) -> Result<(), SQLError> {
    for reference in check_references(expr) {
        attribute(columns, reference.column_name().ok_or_else(system_column)?)?;
    }
    Ok(())
}

impl StatisticsKeys {
    pub fn validate_columns(
        &self,
        columns: &[ColumnDef],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        for &number in &self.columns {
            control.check()?;
            let column =
                crate::catalog::relation_attributes::column_by_number(columns, i64::from(number))
                    .ok_or_else(|| SQLError::UnknownColumn(number.to_string()))?;
            attribute(columns, &column.name)?;
        }
        for expression in &self.expressions {
            control.check()?;
            validate_expression(columns, expression)?;
        }
        Ok(())
    }
}

fn system_column() -> SQLError {
    SQLError::Unsupported("statistics creation on system columns is not supported".into())
}

fn attribute(columns: &[ColumnDef], name: &str) -> Result<i16, SQLError> {
    if is_system_column(name) {
        return Err(system_column());
    }
    let (position, column) = columns
        .iter()
        .enumerate()
        .find(|(_, col)| col.name == name)
        .ok_or_else(|| SQLError::UnknownColumn(name.into()))?;
    if column
        .generated
        .as_ref()
        .is_some_and(|generated| generated.kind == GeneratedColumnKind::Virtual)
    {
        return Err(SQLError::Unsupported(
            "statistics creation on virtual generated columns is not supported".into(),
        ));
    }
    crate::catalog::relation_attributes::column_number(column, position)
}
