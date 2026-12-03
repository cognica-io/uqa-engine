//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The output of a query block that calls window functions. The window results join each input row; with `ORDER BY`, the target list is appended to the row so the sort can still read source columns that the SELECT list leaves out, and the output columns are selected after sorting, as for an ordinary target list.

use super::aggregation::append_distinct_set_projections;
use super::ordering::{attach_final_projection_order, order_projection, FinalProjectionExecution};
use super::{RelationalContext, RelationalResjunk};
use crate::physical::construction::OperatorBuild;
use crate::query::projection::{physical_projections, physical_work_mem_bytes};
use crate::query::CteScope;
use crate::window::{
    prepare_window_plan, read_set_returning_keys, PhysicalWindowExecutor, PreparedWindowPlan,
};
use crate::{PhysicalOperator, RowSchema, Window};
use std::sync::Arc;
use uqa_sql::plan::QueryBlockPlan;
use uqa_sql::{FunctionTypeResolver, SQLError, SQLParam, ScalarExpr};

pub(super) fn attach_window_output<'a, S: Clone + 'static>(
    operator: Box<dyn PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    resjunk: &mut RelationalResjunk,
    type_resolver: &dyn FunctionTypeResolver,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let mut plan = prepare_window_plan(&statement.projections);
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
        let window = WindowOutput {
            work_mem_bytes: physical_work_mem_bytes(execution.runtime)?,
            schema: plan.output_schema(type_resolver, operator.row_schema(), execution.params)?,
            plan,
            keys,
        };
        if statement.order_by.is_empty() {
            operator.attach(|input| {
                attach_unordered_output(input, statement, resjunk, window, execution)
            })
        } else {
            operator.attach(|input| {
                attach_ordered_output(input, statement, resjunk, type_resolver, window, execution)
            })
        }
    })
}

/// The prepared window calls of a query block and the rows they produce.
struct WindowOutput {
    plan: PreparedWindowPlan,
    schema: RowSchema,
    work_mem_bytes: usize,
    /// The set-returning partition and ordering keys that the input expands, which expressions evaluated above the window read instead of calling them again.
    keys: Vec<(uqa_sql::ast::InternalColumnRef, ScalarExpr)>,
}

impl WindowOutput {
    /// Make the projections above the window, including the `DISTINCT ON` and `ORDER BY` expressions appended to them, read the set-returning keys they repeat.
    fn read_keys(&self, projections: &mut [crate::query::PhysicalProjection]) {
        for (_, expression) in projections {
            read_set_returning_keys(expression, &self.keys);
        }
    }
}

/// Without `ORDER BY`, the target list replaces each row as the window results arrive.
fn attach_unordered_output<'a, S: Clone + 'static>(
    operator: Box<dyn PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    resjunk: &mut RelationalResjunk,
    window: WindowOutput,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let mut projections = physical_projections(window.plan.projections());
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
        window.read_keys(&mut projections);
        operator.attach(|input| {
            window_operator(
                input,
                window,
                (execution.context, execution.params, execution.ctes),
            )
        })?;
        operator.attach(|input| {
            attach_final_projection_order(
                input,
                (statement, &output_columns),
                projections,
                execution,
            )
        })
    })
}

/// With `ORDER BY`, the target list is appended to each row so the sort can read source columns the SELECT list leaves out, and the output columns are selected after sorting.
fn attach_ordered_output<'a, S: Clone + 'static>(
    operator: Box<dyn PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    resjunk: &mut RelationalResjunk,
    type_resolver: &dyn FunctionTypeResolver,
    window: WindowOutput,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let context = execution.context;
        let resources = context.expressions.production_resources()?;
        let control = resources.control();
        let mut projected = super::aggregation::hidden_order::prepare(
            statement,
            window.plan.projections(),
            &super::aggregation::hidden_order::SetFunctions {
                catalog: context.catalog,
                resolver: type_resolver,
                schema: &window.schema,
                params: execution.params,
            },
            resjunk,
            &control,
        )?;
        let (mut inputs, input_memory) = projected.inputs.into_parts();
        window.read_keys(&mut inputs);
        projected.inputs = control.finish(inputs, input_memory)?;
        operator.attach(|input| {
            window_operator(input, window, (context, execution.params, execution.ctes))
        })?;
        super::ordering::attach_prepared_order(
            operator, statement, projected, execution, &control,
        )?;
        Ok(())
    })
}

/// The window operator over `operator`'s rows, appending one column per window call.
fn window_operator<'a, S: Clone + 'static>(
    operator: Box<dyn PhysicalOperator + 'a>,
    window: WindowOutput,
    (context, params, ctes): (RelationalContext<'a, S>, &'a [SQLParam], &CteScope<S>),
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let (operator, (source, scope)) = OperatorBuild::run(operator, |operator| {
        Ok((
            operator.row_schema().clone(),
            context.expression_scope(ctes)?,
        ))
    })?;
    Ok(Box::new(Window::with_row_schema_executor(
        operator,
        window.schema,
        Box::new(PhysicalWindowExecutor::new(
            scope,
            window.plan,
            params,
            source,
            window.work_mem_bytes,
        )),
    )))
}
