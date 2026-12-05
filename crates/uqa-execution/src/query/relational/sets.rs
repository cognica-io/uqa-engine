//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Combine repeatable query outputs through bounded set operations and ordering.

use super::{limit::attach_order_limit, RelationalContext};
use crate::query::{
    consumer::QueryOutputMode,
    ordering::identity_order_columns_with_control,
    output::QueryOutput,
    projection::{physical_exec_error, physical_work_mem_bytes},
    CTEScope,
};
use uqa_sql::{ast::SetOpKind, plan::QueryBlockPlan, SQLError, SQLParam};

pub struct SetSpillExecution<'a> {
    kind: SetOpKind,
    all: bool,
    columns: Vec<String>,
    lhs: crate::SharedSpill,
    rhs: crate::SharedSpill,
    order_plan: Option<&'a QueryBlockPlan>,
    output_mode: QueryOutputMode<'a>,
}

impl<'a> SetSpillExecution<'a> {
    pub fn new(
        kind: SetOpKind,
        all: bool,
        columns: Vec<String>,
        lhs: crate::SharedSpill,
        rhs: crate::SharedSpill,
        order_plan: Option<&'a QueryBlockPlan>,
        output_mode: QueryOutputMode<'a>,
    ) -> Self {
        Self {
            kind,
            all,
            columns,
            lhs,
            rhs,
            order_plan,
            output_mode,
        }
    }
}

pub fn combine_set_spills_with_order_output<'a, S: Clone + 'static>(
    context: RelationalContext<'a, S>,
    execution: SetSpillExecution<'a>,
    params: &'a [SQLParam],
    ctes: &CTEScope<S>,
) -> Result<QueryOutput, SQLError> {
    use crate::{ExternalSetOperation, PhysicalOperator};

    let left: Box<dyn PhysicalOperator> = Box::new(crate::SharedSpillScan::new(execution.lhs));
    let right: Box<dyn PhysicalOperator> = Box::new(crate::SharedSpillScan::new(execution.rhs));
    let (left, right, (work_mem, evaluator, resources)) =
        crate::physical::construction::OperatorBuild::pair(left, right, |left, right| {
            let resources = context.expressions.production_resources()?;
            let control = resources.control();
            for input in [left, right] {
                let columns = execution
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, name)| (name.as_str(), i));
                input.attach(|child| {
                    Ok(Box::new(crate::ColumnSelection::with_logical_output(
                        child, columns, &control,
                    )?))
                })?;
            }
            Ok((
                physical_work_mem_bytes(context.runtime)?,
                context.evaluator(params, ctes)?,
                resources,
            ))
        })?;
    let mut operation: Box<dyn PhysicalOperator + '_> = Box::new(
        ExternalSetOperation::new_with_sort_control(
            left,
            right,
            (execution.kind, execution.all),
            None,
            work_mem,
            evaluator.clone(),
            &resources.control(),
        )
        .map_err(physical_exec_error)?,
    );
    if let Some(order_plan) = execution.order_plan {
        operation = crate::physical::construction::OperatorBuild::build(operation, |operation| {
            let output =
                identity_order_columns_with_control(&execution.columns, &resources.control())?;
            operation.attach(|input| {
                attach_order_limit(
                    input,
                    order_plan,
                    &output,
                    context,
                    params,
                    ctes,
                    context.runtime,
                    evaluator,
                    None,
                )
            })
        })?;
    }
    crate::query::collection::collect_query_operator(
        context.runtime,
        execution.columns,
        operation,
        execution.output_mode,
    )
}
