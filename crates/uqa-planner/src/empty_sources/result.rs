//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The scalar target list of a relational input that projects one source-free row.

use uqa_core::memory::ProductionControl;
use uqa_sql::{
    plan::{ComputePlan, QueryBlockPlan, RelationalPlan, SourcePlan},
    routines::RoutineResolution,
    semantics::{sets::static_setness, volatility},
    SQLError, ScalarExpr,
};

pub(crate) fn scalar_projection(
    expression: &ScalarExpr,
    routines: &dyn RoutineResolution,
    catalog: &dyn volatility::VolatilityCatalog,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    Ok(
        !volatility::expr_contains_volatile_function_with_control(catalog, expression, control)?
            && !static_setness::expression_may_return_set_statically_with_control(
                routines, expression, control,
            )?,
    )
}

/// Whether the block projects its input directly, without a sort, aggregate, or other relational boundary.
pub(crate) fn plain_projection(block: &QueryBlockPlan) -> bool {
    matches!(block.compute, ComputePlan::Project)
        && block.having.is_none()
        && block.limit.is_none()
        && block.offset.is_none()
        && !block.distinct
        && block.distinct_on.is_empty()
        && block.group_by.is_empty()
        && block.grouping_sets.is_empty()
        && block.windows.is_empty()
        && block.order_by.is_empty()
        && block.locking.is_empty()
}

#[derive(Clone, Copy)]
pub(crate) enum ResultProjection<'a> {
    Values(&'a [ScalarExpr]),
    Select(&'a QueryBlockPlan),
}

impl<'a> ResultProjection<'a> {
    /// Pulling up the target list must preserve row count and volatile evaluations. A SELECT qualification still belongs to its producer.
    pub(crate) fn inspect(
        source: &'a SourcePlan,
        foldable: &impl Fn(&ScalarExpr) -> Result<bool, SQLError>,
    ) -> Result<Option<Self>, SQLError> {
        let target = match source {
            SourcePlan::Values { rows, .. } => rows,
            SourcePlan::Subquery { body, .. } if body.ctes.is_empty() => match &body.root {
                RelationalPlan::Values { rows, .. } => rows,
                RelationalPlan::QueryBlock(block)
                    if plain_projection(block)
                        && block.from.is_none()
                        && !super::rejects_rows(block.r#where.as_ref()) =>
                {
                    for projection in &block.projections {
                        if !foldable(&projection.expr)? {
                            return Ok(None);
                        }
                    }
                    return Ok(Some(Self::Select(block)));
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let [row] = target.as_slice() else {
            return Ok(None);
        };
        for expression in row {
            if !foldable(expression)? {
                return Ok(None);
            }
        }
        Ok(Some(Self::Values(row)))
    }

    pub(crate) fn width(self) -> usize {
        match self {
            Self::Values(row) => row.len(),
            Self::Select(block) => block.projections.len(),
        }
    }

    pub(crate) fn field(self, position: usize) -> &'a ScalarExpr {
        match self {
            Self::Values(row) => &row[position],
            Self::Select(block) => &block.projections[position].expr,
        }
    }
}
