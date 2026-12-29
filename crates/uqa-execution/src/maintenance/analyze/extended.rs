//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate statistics keys in sample order. Dimensions retain their SQL equality
//! collation and the attribute identity used by the statistics data format.

use super::sample::AnalyzeSample;
use crate::mutation::constraints::index_keys::{index_key_values, IndexExpressionContext};
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{
    ast::{ColumnType, IndexKey},
    catalog::{relation_attributes::column_by_number, statistics::StatisticsKeys},
    schema::{
        dependencies::schema_expr_references_column, expressions::analyze_schema_expression,
        indexes::row_schema, SchemaBindingContext,
    },
    SQLError,
};
use uqa_storage::read_control::StorageReadControl;

pub struct ObservedDimension<'a> {
    pub attribute: i16,
    pub statistics_target: Option<std::num::NonZeroU16>,
    pub ty: ColumnType,
    pub collation: u32,
    pub stored_datum: bool,
    pub values: ProductionVec<'a, Value>,
}

pub struct ObservationSource<'a> {
    pub table: &'a str,
    pub expressions: IndexExpressionContext<'a>,
    pub sample: AnalyzeSample<'a>,
    pub reads: &'a StorageReadControl,
    pub columns: &'a [String],
}

impl<'a> ObservationSource<'a> {
    /// A column list limits bare keys only. An expression has its own attribute.
    pub(crate) fn observe(
        &self,
        keys: &StatisticsKeys,
        context: &SchemaBindingContext<'_, '_>,
    ) -> Result<Option<Vec<ObservedDimension<'a>>>, SQLError> {
        let control: ProductionControl<'a> = self.expressions.control;
        let columns = self
            .expressions
            .catalog
            .index_key_columns(self.table, &control)?
            .ok_or_else(|| SQLError::UnknownTable(self.table.into()))?;
        let row_type = self.expressions.catalog.relation_row_type(self.table)?;
        let schema = row_schema(self.table, &columns, row_type.as_ref())?;
        let count = keys.columns.len() + keys.expressions.len();
        let mut dimensions = Vec::with_capacity(count);
        let mut fields = Vec::with_capacity(count);
        for &attribute in &keys.columns {
            let column = column_by_number(&columns, i64::from(attribute))
                .ok_or_else(|| SQLError::Internal("missing statistics attribute".into()))?;
            if !self.columns.contains(&column.name) {
                return Ok(None);
            }
            let position = schema
                .position(&column.name)
                .ok_or_else(|| SQLError::Internal("missing statistics input".into()))?;
            dimensions.push(ObservedDimension {
                attribute,
                statistics_target: column.analysis_target(),
                ty: column.ty.clone(),
                stored_datum: true,
                collation: schema.column_collation(position).unwrap_or_default(),
                values: ProductionVec::new(control),
            });
            fields.push(IndexKey::Column(column.name.clone()));
        }
        for (position, expr) in keys.expressions.iter().enumerate() {
            control.check()?;
            let analyzed = analyze_schema_expression(context, expr, &schema)?;
            let ty = uqa_sql::schema::indexes::key_expression_type(expr, analyzed.ty.clone())
                .ok_or_else(|| SQLError::Internal("unknown statistics expression type".into()))?;
            dimensions.push(ObservedDimension {
                attribute: -uqa_sql::catalog::relation_attributes::consecutive_number(position)?,
                statistics_target: None,
                collation: analyzed.collation,
                stored_datum: analyzed.returns_column_datum(&ty, &control)?,
                ty,
                values: ProductionVec::new(control),
            });
            fields.push(IndexKey::Expression(Box::new(analyzed.expression)));
        }
        self.sample.visit_rows(
            self.table,
            self.expressions,
            self.reads,
            |name| {
                fields.iter().any(|key| match key {
                    IndexKey::Column(column) => column == name,
                    IndexKey::Expression(expr) => schema_expr_references_column(expr, name),
                })
            },
            |document| {
                let row = index_key_values(self.expressions, self.table, &fields, document)?;
                for (dimension, value) in dimensions.iter_mut().zip(row) {
                    dimension
                        .values
                        .push_produced(control.retain_external_value(value)?)?;
                }
                Ok(())
            },
        )?;
        Ok(Some(dimensions))
    }
}
