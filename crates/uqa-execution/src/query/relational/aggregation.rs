//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Aggregate, DISTINCT, and ordering-key preparation.

use crate::{ExpressionEvaluator, FunctionTypeResolver, ProjectionTarget, RowSchema, ScalarExpr};
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::ast::InternalColumnRef;
use uqa_sql::plan::{ProjectionPlan, QueryBlockPlan};
use uqa_sql::{SQLError, SQLParam};

use crate::query::{OutputColumnMapping, PhysicalProjection};
use uqa_sql::semantics::sets::SetFunctionCatalog;

#[cfg(test)]
mod tests;

type PreparedOrderSetProjections = (Option<QueryBlockPlan>, Vec<(usize, InternalColumnRef)>);

/// The aggregate executor and its output operator read the same immutable positional layout.
pub(super) fn aggregate_output_schema(
    projections: &[ProjectionPlan],
    input: &RowSchema,
    evaluator: &dyn ExpressionEvaluator,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let labels = uqa_sql::semantics::projection_labels_with_control(projections, &[], control)?;
    let mut types = ProductionVec::new(*control);
    types.reserve(projections.len())?;
    for projection in projections {
        let ty = evaluator.projection_type_with_control(&projection.expr, input, control)?;
        types.push_produced(control.finish(ty, control.empty_reservation())?)?;
    }
    RowSchema::with_column_metadata_with_control(
        None,
        labels
            .iter()
            .zip(types.iter())
            .zip(projections)
            .map(|((name, ty), projection)| {
                (name, ty.as_deref(), input.input_collation(&projection.expr))
            }),
        control,
    )
}

pub fn prepare_order_set_projections(
    engine: &dyn SetFunctionCatalog,
    type_resolver: &dyn FunctionTypeResolver,
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    projections: &mut Vec<PhysicalProjection>,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<PreparedOrderSetProjections, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let order = hidden_order::select(
        statement,
        output_columns,
        projections,
        &hidden_order::SetFunctions {
            catalog: engine,
            resolver: type_resolver,
            schema,
            params,
        },
        &control,
    )?;
    let mut resjunk = Vec::new();
    for key in order.hidden.iter() {
        projections.push((
            ProjectionTarget::Internal(key.column),
            key.expression.clone(),
        ));
        resjunk.push((key.index, key.column));
    }
    let mut prepared = None;
    for (index, replacement) in order
        .replacements
        .into_uncontrolled()
        .expect("ordinary order terms")
        .into_iter()
        .enumerate()
    {
        if let Some(expression) = replacement {
            prepared.get_or_insert_with(|| statement.clone()).order_by[index].expr = expression;
        }
    }
    Ok((prepared, resjunk))
}

pub(super) mod hidden_order;

pub fn append_distinct_set_projections(
    statement: &QueryBlockPlan,
    output_columns: &[OutputColumnMapping],
    projections: &mut Vec<PhysicalProjection>,
) -> Result<Vec<(usize, InternalColumnRef)>, SQLError> {
    let mut columns = Vec::new();
    visit_distinct_set_projections(
        statement,
        output_columns,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        |index, column, expression| {
            projections.push((ProjectionTarget::Internal(column), expression.clone()));
            columns.push((index, column));
            Ok(())
        },
    )?;
    Ok(columns)
}

pub(super) fn visit_distinct_set_projections<'a>(
    statement: &'a QueryBlockPlan,
    output_columns: &'a [OutputColumnMapping],
    control: &uqa_core::memory::ProductionControl<'_>,
    mut observe: impl FnMut(usize, InternalColumnRef, &'a ScalarExpr) -> Result<(), SQLError>,
) -> Result<uqa_sql::ast::InternalRelationId, SQLError> {
    let relation = uqa_sql::ast::InternalRelationId::allocate();
    let mut count = 0;
    for (index, expression) in statement.distinct_on.iter().enumerate() {
        if crate::query::ordering::prior_distinct_key_index_with_control(
            statement,
            index,
            expression,
            output_columns,
            control,
        )?
        .is_some()
        {
            continue;
        }
        if crate::query::ordering::distinct_output_target_position_with_control(
            statement,
            expression,
            output_columns,
            control,
        )?
        .is_some()
        {
            continue;
        }
        let expression = crate::query::ordering::resolve_order_expression_with_control(
            expression,
            output_columns,
            control,
        )?;
        observe(index, relation.column(count), expression)?;
        count += 1;
    }
    Ok(relation)
}

mod aggregate_keys;
pub(super) use aggregate_keys::native_aggregate_keys;
pub use aggregate_keys::{prepare_aggregate_key_statement, AggregateKeyStatement};
