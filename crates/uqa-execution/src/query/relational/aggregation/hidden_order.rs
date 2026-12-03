//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select hidden ORDER BY targets and borrow their expressions until the projection is built.

use crate::query::{
    ordering::{
        one_based_output_position, output_target_position_with_control,
        resolve_order_expression_with_control, target_expression,
    },
    OutputColumnMapping, PhysicalProjection,
};
use crate::{FunctionTypeResolver, RowSchema};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::{InternalColumnRef, InternalRelationId},
    plan::{ComputePlan, QueryBlockPlan},
    semantics::{
        aggregates::exprs_match_with_control,
        sets::{validation::expression_may_return_set_with_control, SetFunctionCatalog},
    },
    SQLError, SQLParam, ScalarExpr,
};

pub(in crate::query::relational) struct OrderedProjection {
    pub(in crate::query::relational) inputs: Produced<Vec<PhysicalProjection>>,
    pub(in crate::query::relational) output: Produced<Vec<OutputColumnMapping>>,
    pub(in crate::query::relational) replacements: Produced<Vec<Option<ScalarExpr>>>,
}

pub(in crate::query::relational) fn prepare(
    statement: &QueryBlockPlan,
    targets: &[uqa_sql::plan::ProjectionPlan],
    sets: &SetFunctions<'_>,
    resjunk: &mut super::super::RelationalResjunk,
    control: &ProductionControl<'_>,
) -> Result<OrderedProjection, SQLError> {
    let mut layout =
        crate::query::ordering::target_layout::build(targets, sets.schema, true, control)?;
    let mut distinct_columns = ProductionVec::new(*control);
    distinct_columns.extend_from_slice(&resjunk.distinct_on)?;
    super::visit_distinct_set_projections(
        statement,
        &layout.output,
        control,
        |index, column, expression| {
            append_projection(&mut layout.projections, column, expression, control)?;
            distinct_columns.push_copy((index, column))?;
            Ok(())
        },
    )?;
    let selected = select(
        statement,
        &layout.output,
        &layout.projections,
        sets,
        control,
    )?;
    let mut order_columns = ProductionVec::new(*control);
    order_columns.extend_from_slice(&resjunk.order_by)?;
    for key in selected.hidden.iter() {
        append_projection(&mut layout.projections, key.column, key.expression, control)?;
        order_columns.push_copy((key.index, key.column))?;
    }
    resjunk.install_keys(distinct_columns.finish()?, order_columns.finish()?, control);
    Ok(OrderedProjection {
        inputs: layout.projections.finish()?,
        replacements: selected.replacements,
        output: layout.output,
    })
}

#[derive(Clone, Copy)]
pub(super) struct HiddenKey<'a> {
    pub(super) index: usize,
    pub(super) column: InternalColumnRef,
    pub(super) expression: &'a ScalarExpr,
}

pub(in crate::query::relational) struct HiddenOrder<'a> {
    pub(super) hidden: Produced<Vec<HiddenKey<'a>>>,
    pub(super) replacements: Produced<Vec<Option<ScalarExpr>>>,
}

fn append_projection(
    inputs: &mut ProductionVec<'_, PhysicalProjection>,
    column: InternalColumnRef,
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    inputs.reserve(1)?;
    let (expression, memory) = expression.clone_with_control(control)?.into_parts();
    inputs.push_produced(control.finish(
        (crate::ProjectionTarget::Internal(column), expression),
        memory,
    )?)?;
    Ok(())
}

pub(in crate::query::relational) struct SetFunctions<'a> {
    pub(in crate::query::relational) catalog: &'a dyn SetFunctionCatalog,
    pub(in crate::query::relational) resolver: &'a dyn FunctionTypeResolver,
    pub(in crate::query::relational) schema: &'a RowSchema,
    pub(in crate::query::relational) params: &'a [SQLParam],
}

pub(in crate::query::relational) fn select<'a>(
    statement: &'a QueryBlockPlan,
    output: &'a [OutputColumnMapping],
    projections: &[PhysicalProjection],
    sets: &SetFunctions<'_>,
    control: &ProductionControl<'_>,
) -> Result<HiddenOrder<'a>, SQLError> {
    let relation = InternalRelationId::allocate();
    let mut hidden = ProductionVec::<HiddenKey<'a>>::new(*control);
    let mut replacements = ProductionVec::new(*control);
    for (index, term) in statement.order_by.iter().enumerate() {
        control.check()?;
        replacements.reserve(1)?;
        let target = output_target_position_with_control(statement, &term.expr, output, control)?;
        let replacement = if let Some(target) = target {
            control.finish(
                (!target.direct)
                    .then(|| one_based_output_position(target.position))
                    .transpose()?,
                control.empty_reservation(),
            )?
        } else {
            let expression = resolve_order_expression_with_control(&term.expr, output, control)?;
            let mut existing = None;
            if !statement.with_ties {
                for (target, projected) in projections {
                    if exprs_match_with_control(projected, expression, control)? {
                        existing = Some(target_expression(target, control)?);
                        break;
                    }
                }
                if existing.is_none() {
                    for key in hidden.iter() {
                        if exprs_match_with_control(key.expression, expression, control)? {
                            existing = Some(control.finish(
                                ScalarExpr::InternalColumn(key.column),
                                control.empty_reservation(),
                            )?);
                            break;
                        }
                    }
                }
            }
            if let Some(existing) = existing {
                let (value, memory) = existing.into_parts();
                control.finish(Some(value), memory)?
            } else if statement.with_ties
                || matches!(statement.compute, ComputePlan::Window)
                || expression_may_return_set_with_control(
                    sets.catalog,
                    sets.resolver,
                    expression,
                    sets.schema,
                    sets.params,
                    control,
                )?
            {
                let column = relation.column(hidden.len());
                hidden.push_copy(HiddenKey {
                    index,
                    column,
                    expression,
                })?;
                control.finish(
                    Some(ScalarExpr::InternalColumn(column)),
                    control.empty_reservation(),
                )?
            } else {
                control.finish(None, control.empty_reservation())?
            }
        };
        replacements.push_produced(replacement)?;
    }
    Ok(HiddenOrder {
        hidden: hidden.finish()?,
        replacements: replacements.finish()?,
    })
}
