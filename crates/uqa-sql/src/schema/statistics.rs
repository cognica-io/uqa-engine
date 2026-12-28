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
    ast::{
        ColumnDef, ColumnType, Expr, ExpressionPseudoType, GeneratedColumnKind, IndexKey,
        StatisticsKind, StatisticsSelection,
    },
    catalog::{
        index::operator_classes::has_default_btree_operator_class, statistics::StatisticsKeys,
    },
    SQLError, SQLNotice,
};

/// `PostgreSQL` uses `STATS_MAX_DIMENSIONS` and `MAX_STATISTICS_TARGET` for these limits.
pub const MAX_DIMENSIONS: usize = 8;
pub const MAX_TARGET: i16 = 10_000;
pub const DEFAULT_TARGET: i16 = 100;

pub(crate) fn valid_target(target: i16) -> bool {
    (0..=MAX_TARGET).contains(&target)
}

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
        Ok(n) if valid_target(n) => (Some(n), None),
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

pub struct BoundStatisticsKeys(Vec<BoundKey>);

enum BoundKey {
    Column(String),
    Expression(Box<Expr>, ColumnType),
}

impl BoundStatisticsKeys {
    pub fn bind(
        context: &SchemaBindingContext<'_, '_>,
        table: &str,
        columns: &[ColumnDef],
        fields: Vec<IndexKey>,
    ) -> Result<Self, SQLError> {
        let mut bound = Vec::with_capacity(fields.len());
        for key in fields {
            let key = match key {
                IndexKey::Column(name) => BoundKey::Column(name),
                IndexKey::Expression(mut expression) => {
                    let ty = bind_key_expression(
                        context.catalog,
                        context.binding,
                        table,
                        &mut expression,
                        ExpressionSite::Statistics(columns),
                    )?;
                    if let Some(name) = ty
                        .as_ref()
                        .and_then(|ty| keys::expression_column(&expression, ty, columns))
                    {
                        BoundKey::Column(name)
                    } else {
                        BoundKey::Expression(
                            expression,
                            ty.unwrap_or(ColumnType::Pseudo(ExpressionPseudoType::Unknown)),
                        )
                    }
                }
            };
            bound.push(key);
        }
        Ok(Self(bound))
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
        let single = self.0.len() == 1;
        let mut numbers = Vec::new();
        let mut expressions = Vec::new();
        for key in self.0 {
            match key {
                BoundKey::Column(name) => numbers.push(statistics_column(columns, &name)?),
                BoundKey::Expression(expr, ty) => {
                    validate_expression(columns, &expr)?;
                    if !single && !has_default_btree_operator_class(&ty) {
                        return Err(SQLError::Unsupported(format!(
                            "expression cannot be used in multivariate statistics because its type {} has no default btree operator class",ty.display_name()
                        )));
                    }
                    expressions.push(*expr);
                }
            }
        }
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
            statistics_column(columns, &column.name)?;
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

// Expression inputs need not be orderable. The selected result type is
// checked only for expressions that participate in a multivariate key.
fn statistics_column(columns: &[ColumnDef], name: &str) -> Result<i16, SQLError> {
    let (position, column) = attribute(columns, name)?;
    if !has_default_btree_operator_class(&column.ty) {
        return Err(SQLError::Unsupported(format!(
            "column \"{name}\" cannot be used in statistics because its type {} has no default btree operator class",column.ty.display_name()
        )));
    }
    crate::catalog::relation_attributes::column_number(column, position)
}

fn attribute<'a>(columns: &'a [ColumnDef], name: &str) -> Result<(usize, &'a ColumnDef), SQLError> {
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
    Ok((position, column))
}
