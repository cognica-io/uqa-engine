//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projection expansion, output mapping, and physical execution utilities.

use crate::{PhysicalOperator, ProjectionTarget, ScalarExpr};
use uqa_sql::plan::{ProjectionPlan, QueryBlockPlan};
use uqa_sql::SQLError;

use crate::query::runtime::QueryRuntimeView;

use crate::query::{CTEScope, PhysicalProjection};
use uqa_sql::semantics::projection_columns;

pub fn projection_set_batch_size<S: Clone>(
    statement: &QueryBlockPlan,
    ctes: &CTEScope<S>,
) -> usize {
    if ctes.streams_command_progress()
        || statement.limit.is_some()
            && statement.order_by.is_empty()
            && !statement.distinct
            && statement.distinct_on.is_empty()
    {
        1
    } else {
        crate::DEFAULT_BATCH_SIZE
    }
}

pub use uqa_sql::semantics::expand_from_star_columns;

pub use uqa_sql::binding::catalog_sources::user_function_output_columns;

pub use crate::physical::physical_exec_error;

pub fn close_after_physical_failure(
    operator: &mut dyn PhysicalOperator,
    error: crate::ExecError,
    stage: &str,
) -> SQLError {
    match operator.close() {
        Ok(()) => physical_exec_error(error),
        Err(close_error) => physical_exec_error(error).with_cleanup(
            physical_exec_error(close_error),
            format!("operator close after {stage} failure"),
        ),
    }
}

pub fn physical_work_mem_bytes(runtime: QueryRuntimeView<'_>) -> Result<usize, SQLError> {
    runtime.work_mem_bytes()
}

pub fn physical_projections(projections: &[ProjectionPlan]) -> Vec<PhysicalProjection> {
    let labels = projection_columns(projections);
    projections
        .iter()
        .enumerate()
        .map(|(index, projection)| {
            (
                ProjectionTarget::Column(labels[index].clone()),
                projection.expr.clone(),
            )
        })
        .collect()
}

pub(crate) fn owned_physical_projection(
    target: uqa_core::memory::Produced<ProjectionTarget>,
    expression: &ScalarExpr,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<
    (
        uqa_core::memory::Produced<ProjectionTarget>,
        uqa_sql::plan::OwnedScalarExpr,
    ),
    SQLError,
> {
    let expression = expression.copy_for_rewrite(control)?;
    Ok((target, expression))
}

pub(crate) fn owned_projection_column(
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<ProjectionTarget>, SQLError> {
    let (name, memory) = control.copy_text(name)?.into_parts();
    Ok(control.finish(ProjectionTarget::Column(name), memory)?)
}

pub(crate) fn copy_physical_projection(
    projection: &PhysicalProjection,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<
    (
        uqa_core::memory::Produced<ProjectionTarget>,
        uqa_sql::plan::OwnedScalarExpr,
    ),
    SQLError,
> {
    let target = match &projection.0 {
        ProjectionTarget::Column(name) => owned_projection_column(name, control)?,
        ProjectionTarget::Internal(column) => control.finish(
            ProjectionTarget::Internal(*column),
            control.empty_reservation(),
        )?,
    };
    owned_physical_projection(target, &projection.1, control)
}
pub fn projection_target_expression(target: &ProjectionTarget) -> ScalarExpr {
    match target {
        ProjectionTarget::Column(column) => ScalarExpr::Column(column.clone().into()),
        ProjectionTarget::Internal(column) => ScalarExpr::InternalColumn(*column),
    }
}

pub use uqa_sql::semantics::expand_bound_projection_stars;

pub use uqa_sql::semantics::visible_projection_source_position;

#[cfg(test)]
mod tests;
