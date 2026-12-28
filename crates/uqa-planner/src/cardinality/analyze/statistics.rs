//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compile the sampled columns and expression keys into their catalog datums.

use super::{
    collect_expression,
    multivariate::{collect, Dimension},
    ExpressionStatistics,
};
use crate::cardinality::stored_column_statistics::limits;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    ArrayValue, Value,
};
use uqa_sql::{
    ast::ColumnType,
    catalog::statistics::{data, StatisticsObject, StatisticsSample},
    expr::SQLValueCatalog,
    SQLError,
};

#[derive(Clone, Copy)]
pub struct StatisticsInput<'a> {
    pub attribute: i16,
    pub stored_datum: bool,
    pub collation: u32,
    pub ty: &'a ColumnType,
    pub values: &'a [Value],
}

pub fn build_sample(
    object: &StatisticsObject,
    inputs: &[StatisticsInput<'_>],
    population: u64,
    catalog: Option<&dyn SQLValueCatalog>,
    control: ProductionControl<'_>,
    project: impl Fn(&ColumnType, u32, ExpressionStatistics) -> Result<Value, SQLError>,
) -> Result<Produced<StatisticsSample>, SQLError> {
    build_sample_with_defaults(
        object,
        inputs,
        population,
        catalog,
        control,
        limits::MCV_VALUES,
        project,
    )
}

/// A statistics object's own target takes precedence over its input columns.
pub fn build_sample_with_defaults(
    object: &StatisticsObject,
    inputs: &[StatisticsInput<'_>],
    population: u64,
    catalog: Option<&dyn SQLValueCatalog>,
    control: ProductionControl<'_>,
    column_target: usize,
    project: impl Fn(&ColumnType, u32, ExpressionStatistics) -> Result<Value, SQLError>,
) -> Result<Produced<StatisticsSample>, SQLError> {
    let target = match object.target {
        Some(n) => usize::try_from(n).map_err(|_| super::invalid("negative statistics target"))?,
        None => column_target,
    };
    let mut memory = control.empty_reservation();
    let mut take = |data: Produced<Vec<u8>>| {
        let (bytes, lease) = data.into_parts();
        memory = control.combine(memory.take(), lease);
        Value::Bytes(bytes)
    };
    let mut sample = StatisticsSample {
        ndistinct: Value::Null,
        dependencies: Value::Null,
        mcv: Value::Null,
        expressions: Value::Null,
    };
    if !object.keys.kinds.is_empty() {
        let dimensions = inputs
            .iter()
            .map(|input| Dimension {
                attribute: input.attribute,
                collation: input.collation,
                values: input.values,
            })
            .collect::<Vec<_>>();
        let estimates = collect(
            &dimensions,
            population,
            &object.keys.kinds,
            target,
            catalog,
            control,
        )?;
        if !estimates.distinct.is_empty() {
            sample.ndistinct = take(data::ndistinct(
                estimates
                    .distinct
                    .iter()
                    .map(|d| (d.attributes.as_slice(), d.count)),
                control,
            )?);
        }
        if !estimates.dependencies.is_empty() {
            sample.dependencies = take(data::dependencies(
                estimates
                    .dependencies
                    .iter()
                    .map(|d| (d.determinants.as_slice(), d.dependent, d.degree)),
                control,
            )?);
        }
        if !estimates.common.is_empty() {
            sample.mcv = take(data::common::encode(
                inputs.iter().map(|d| (d.ty, d.values)),
                &estimates.common,
                catalog,
                control,
            )?);
        }
    }
    if !object.keys.expressions.is_empty() {
        let mut rows = ProductionVec::new(control);
        for input in inputs.iter().filter(|input| input.attribute < 0) {
            let stats = collect_expression(input, target, catalog, control)?;
            let row = project(input.ty, input.collation, stats)?;
            rows.push_produced(control.retain_external_value(row)?)?;
        }
        let (rows, lease) = ArrayValue::try_new_with_control(rows.finish()?, &control)?
            .ok_or_else(|| super::invalid("invalid expression statistics array"))?
            .into_parts();
        memory = control.combine(memory, lease);
        sample.expressions =
            Value::Array(rows.with_element_type_oid(Some(StatisticsSample::expression_type_oid())));
    }
    Ok(control.finish(sample, memory)?)
}
