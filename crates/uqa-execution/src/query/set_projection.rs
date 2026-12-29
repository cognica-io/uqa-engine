//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical expansion of set-returning SELECT-list calls.

use crate::query::routine_invocation::SQLRoutineInvoker;
use crate::query::table_functions::{
    registered_table_function_rows, RetainedTableFunctionRows, TableFunctionCall, TableFunctionRows,
};
use crate::query::PhysicalProjection;
use crate::scalar::plan::PlanSubqueryArena;
use crate::{
    eval_call_arguments, Batch, ExecResult, OwnedPhysicalRow, PhysicalOperator,
    PhysicalProjectRows, PhysicalRow, Project, ProjectionTarget, RowSchema, ScalarEvalContext,
    ScalarExpr, SharedExpressionEvaluator,
};
use std::sync::Arc;
use uqa_core::memory::ProductionControl;
use uqa_core::Value;
use uqa_sql::semantics::sets::rewrite::{OwnedProjection, OwnedSetProjectionPlan};
use uqa_sql::semantics::sets::{SetFunctionCall, SetFunctionCatalog, SetProjectionPlan};
use uqa_sql::{SQLError, SQLParam};

/// Function invocation and scoped expression services consumed by a set-expansion operator.
pub trait SetFunctionRuntime:
    crate::query::expression::ScalarExpressionContext + SQLRoutineInvoker
{
    fn has_registered_table_function(&self, name: &str) -> bool;
    fn table_function_rows(
        &self,
        call: TableFunctionCall<'_>,
        params: &[SQLParam],
        row: Option<&OwnedPhysicalRow>,
    ) -> Result<TableFunctionRows, SQLError>;

    /// A FROM source can retain its invoking session while the executor
    /// pulls rows. Projection callbacks still return owned rows.
    fn table_source_rows<'a>(
        self: Arc<Self>,
        call: TableFunctionCall<'_>,
        params: &[SQLParam],
        row: Option<&OwnedPhysicalRow>,
        control: &ProductionControl<'_>,
    ) -> Result<super::table_functions::TableFunctionScan<'a>, SQLError>
    where
        Self: 'a,
    {
        self.table_function_rows_with_control(call, params, row, control)
    }

    /// Retain a runtime-described result for schema binding. Native producers also admit their SQL names before allocation.
    fn table_function_rows_with_control(
        &self,
        call: TableFunctionCall<'_>,
        params: &[SQLParam],
        row: Option<&OwnedPhysicalRow>,
        control: &ProductionControl<'_>,
    ) -> Result<RetainedTableFunctionRows, SQLError> {
        control.check()?;
        self.table_function_rows(call, params, row)?
            .retain_columns(control)
    }
}

pub(crate) fn bind_set_argument(
    evaluator: &dyn crate::ExpressionEvaluator,
    expression: uqa_sql::plan::OwnedScalarExpr,
    schema: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<uqa_sql::plan::OwnedScalarExpr, SQLError> {
    if control.budget().is_none() {
        let (expression, _) = expression.finish(control)?.into_parts();
        return Ok(uqa_sql::plan::OwnedScalarExpr::uncontrolled(
            evaluator.bind_type_introspection(expression, schema),
        ));
    }
    evaluator.bind_type_introspection_owned(expression, schema, control)
}

enum SetFunctionState {
    Scalar(Value),
    Set {
        columns: Vec<String>,
        composite_oid: Option<u32>,
        rows: PhysicalProjectRows,
        exhausted: bool,
    },
}

struct SetExpansion {
    input: OwnedPhysicalRow,
    calls: Vec<SetFunctionState>,
    has_set: bool,
    scalar_emitted: bool,
}

impl SetExpansion {
    fn close(&mut self) -> ExecResult<()> {
        close_calls(&mut self.calls)
    }

    fn next_values(&mut self) -> ExecResult<Option<Vec<Value>>> {
        if !self.has_set {
            if self.scalar_emitted {
                return Ok(None);
            }
            self.scalar_emitted = true;
            return Ok(Some(
                self.calls
                    .iter()
                    .map(|call| match call {
                        SetFunctionState::Scalar(value) => value.clone(),
                        SetFunctionState::Set { .. } => unreachable!("has_set is false"),
                    })
                    .collect(),
            ));
        }

        let mut produced = false;
        let mut values = Vec::with_capacity(self.calls.len());
        for call in &mut self.calls {
            match call {
                SetFunctionState::Scalar(value) => values.push(value.clone()),
                SetFunctionState::Set {
                    columns,
                    composite_oid,
                    rows,
                    exhausted,
                } => {
                    if *exhausted {
                        values.push(Value::Null);
                        continue;
                    }
                    if let Some(row) = rows.next() {
                        produced = true;
                        values.push(set_row_value(row?, columns, *composite_oid));
                    } else {
                        *exhausted = true;
                        values.push(Value::Null);
                    }
                }
            }
        }
        Ok(produced.then_some(values))
    }
}

fn close_calls(calls: &mut [SetFunctionState]) -> ExecResult<()> {
    let mut result = Ok(());
    for call in calls {
        if let SetFunctionState::Set {
            rows, exhausted, ..
        } = call
        {
            *exhausted = true;
            result = crate::physical::with_cleanup(
                result,
                rows.close().map_err(Into::into),
                "close set-returning call",
            );
        }
    }
    result
}

fn set_row_value(row: PhysicalRow, columns: &[String], composite_oid: Option<u32>) -> Value {
    let values = row.into_physical_values();
    // A one-attribute composite retains its row identity and field name.
    if values.len() == 1 && composite_oid.is_none() {
        return values.into_iter().next().unwrap_or(Value::Null);
    }
    debug_assert_eq!(columns.len(), values.len());
    Value::Record(uqa_core::RecordValue::from_parts(
        columns.iter().cloned().zip(values).collect(),
        composite_oid,
    ))
}

/// Projection and output batching applied after set expansion.
pub struct SetProjectionOutput<P = Vec<PhysicalProjection>> {
    pub projections: P,
    pub pass_through: bool,
    pub batch_size: usize,
}

pub fn build_set_projection<'a>(
    operator: Box<dyn PhysicalOperator + 'a>,
    catalog: &dyn SetFunctionCatalog,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    evaluator: SharedExpressionEvaluator<'a>,
    work_mem: usize,
    output: SetProjectionOutput<impl IntoIterator<Item = PhysicalProjection>>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    build_set_projection_with_control(
        operator,
        catalog,
        runtime,
        params,
        evaluator,
        (
            work_mem,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        ),
        output,
    )
}

pub(crate) fn build_set_projection_with_control<'a>(
    operator: Box<dyn PhysicalOperator + 'a>,
    catalog: &dyn SetFunctionCatalog,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    evaluator: SharedExpressionEvaluator<'a>,
    (work_mem, control): (usize, &uqa_core::memory::ProductionControl<'_>),
    output: SetProjectionOutput<impl IntoIterator<Item = PhysicalProjection>>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let SetProjectionOutput {
        projections,
        pass_through,
        batch_size: output_batch_size,
    } = output;
    let projections = projections.into_iter().map(|(target, expression)| {
        if control.budget().is_none() {
            return Ok((
                control.finish(target, None)?,
                uqa_sql::plan::OwnedScalarExpr::uncontrolled(expression),
            ));
        }
        super::projection::copy_physical_projection(&(target, expression), control)
    });
    build_owned_set_projection(
        operator,
        catalog,
        runtime,
        params,
        evaluator,
        (work_mem, control),
        SetProjectionOutput {
            projections,
            pass_through,
            batch_size: output_batch_size,
        },
    )
}

pub(super) fn build_owned_set_projection<'a>(
    operator: Box<dyn PhysicalOperator + 'a>,
    catalog: &dyn SetFunctionCatalog,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    evaluator: SharedExpressionEvaluator<'a>,
    (work_mem, control): (usize, &ProductionControl<'_>),
    output: SetProjectionOutput<impl IntoIterator<Item = Result<OwnedProjection, SQLError>>>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let (mut operator, plan) =
        crate::physical::construction::OperatorBuild::run(operator, |input| {
            OwnedSetProjectionPlan::new(
                catalog,
                runtime.as_ref(),
                output.projections,
                input.row_schema(),
                params,
                control,
            )
        })?;
    let (mut calls, _call_slots) = plan.calls.into_parts();
    // Calls assigned to the same level retain their left-to-right evaluation order.
    calls.sort_unstable_by_key(|call| (call.level, call.placeholder.attribute()));
    let mut calls = calls.into_iter().peekable();
    while let Some(first) = calls.peek() {
        let level = first.level;
        let selected = std::iter::from_fn(|| calls.next_if(|call| call.level == level));
        operator = Box::new(SetProjection::from_level(
            operator,
            Arc::clone(&runtime),
            params,
            evaluator.clone(),
            selected,
            (None, output.batch_size),
            control,
        )?);
    }
    let (projections, _output_slots) = plan.projections.into_parts();
    let projections = projections.into_iter().map(Ok);
    let pass_through = output.pass_through;
    let project = if pass_through {
        Project::appending_selected_targets(operator, projections, evaluator, control)?
    } else {
        Project::with_owned_target_evaluator(operator, projections, evaluator, control)?
    };
    project.with_memory_budget(work_mem).into_boxed(control)
}

mod operator;
pub use operator::SetProjection;
