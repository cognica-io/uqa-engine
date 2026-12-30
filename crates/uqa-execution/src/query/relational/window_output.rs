//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The output of a query block that calls window functions. The window results join each input row; with `ORDER BY`, the target list is appended to the row so the sort can still read source columns that the SELECT list leaves out, and the output columns are selected after sorting, as for an ordinary target list.

use super::aggregation::append_distinct_set_projections;
use super::ordering::{attach_final_projection_order, order_projection, FinalProjectionExecution};
use super::RelationalResjunk;
use crate::physical::construction::OperatorBuild;
use crate::query::projection::{physical_projections, physical_work_mem_bytes};
use crate::query::PhysicalProjection;
use crate::window::{extract_windows, read_set_returning_keys, PhysicalWindowExecutor};
use crate::{PhysicalOperator, Window};
use std::sync::Arc;
use uqa_sql::plan::QueryBlockPlan;
use uqa_sql::{FunctionTypeResolver, SQLError, ScalarExpr};

pub(super) fn attach_window_output<'a, S: Clone + 'static>(
    operator: Box<dyn PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    resjunk: &mut RelationalResjunk,
    type_resolver: &dyn FunctionTypeResolver,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let context = execution.context;
        if statement.order_by.is_empty() {
            let mut projections = physical_projections(&statement.projections);
            let output_columns = order_projection(&statement.projections, operator.row_schema())?
                .1
                .into_iter()
                .enumerate()
                .map(|(position, (output, _))| (output, ScalarExpr::Position(position)))
                .collect::<Vec<_>>();
            resjunk.distinct_on.extend(append_distinct_set_projections(
                statement,
                &output_columns,
                &mut projections,
            )?);
            attach_window_values(operator, &mut projections, type_resolver, &execution)?;
            operator.attach(|input| {
                attach_final_projection_order(
                    input,
                    (statement, &output_columns),
                    projections,
                    execution,
                )
            })
        } else {
            let resources = context.expressions.production_resources()?;
            let control = resources.control();
            let mut projected = super::aggregation::hidden_order::prepare(
                statement,
                &statement.projections,
                &super::aggregation::hidden_order::SetFunctions {
                    catalog: context.catalog,
                    resolver: type_resolver,
                    schema: operator.row_schema(),
                    params: execution.params,
                },
                resjunk,
                &control,
            )?;
            let (mut inputs, input_memory) = projected.inputs.into_parts();
            attach_window_values(operator, &mut inputs, type_resolver, &execution)?;
            projected.inputs = control.finish(inputs, input_memory)?;
            super::ordering::attach_prepared_order(
                operator, statement, projected, execution, &control,
            )
        }
    })
}

/// Evaluate all windows over the current rows after grouping and before
/// evaluating the visible and hidden expressions that read their results.
pub(super) fn attach_window_values<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    projections: &mut [PhysicalProjection],
    type_resolver: &dyn FunctionTypeResolver,
    execution: &FinalProjectionExecution<'a, '_, S>,
) -> Result<(), SQLError> {
    let Some(mut plan) = extract_windows(projections) else {
        return Ok(());
    };
    let input = operator.row_schema().clone();
    let resources = execution.context.expressions.production_resources()?;
    let control = resources.control();
    let keys = plan.take_set_returning_keys(&mut |expression| {
        uqa_sql::semantics::sets::validation::expression_may_return_set_with_control(
            execution.context.catalog,
            type_resolver,
            expression,
            &input,
            execution.params,
            &control,
        )
    })?;
    if !keys.is_empty() {
        // Set-returning partition and ordering keys expand the input rows before the windows see them.
        let runtime = execution.context.expression_scope(execution.ctes)?;
        let work_mem = physical_work_mem_bytes(execution.runtime)?;
        operator.attach(|input| {
            crate::query::set_projection::build_owned_set_projection(
                input,
                execution.context.catalog,
                runtime,
                execution.params,
                Arc::clone(&execution.evaluator),
                (work_mem, &control),
                crate::query::set_projection::SetProjectionOutput {
                    projections: keys.iter().map(|(column, expression)| {
                        let target = control.finish(
                            crate::ProjectionTarget::Internal(*column),
                            control.empty_reservation(),
                        )?;
                        crate::query::projection::owned_physical_projection(
                            target, expression, &control,
                        )
                    }),
                    pass_through: true,
                    batch_size: crate::DEFAULT_BATCH_SIZE,
                },
            )
        })?;
    }

    for (_, expression) in projections {
        read_set_returning_keys(expression, &keys);
    }
    let source = operator.row_schema().clone();
    let schema = plan.output_schema(type_resolver, &source, execution.params)?;
    let scope = execution.context.expression_scope(execution.ctes)?;
    let executor = PhysicalWindowExecutor::new(
        scope,
        plan,
        execution.params,
        source,
        physical_work_mem_bytes(execution.runtime)?,
    );
    operator.attach(|input| {
        Ok(Box::new(Window::with_row_schema_executor(
            input,
            schema,
            Box::new(executor),
        )))
    })
}
