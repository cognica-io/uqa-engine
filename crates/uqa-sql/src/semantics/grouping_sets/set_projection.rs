//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Grouped set-returning expressions expand once per distinct input before aggregation.

use super::preparation::{group_slots, output_slots, Preparation};
use crate::ast::{InternalColumnRef, InternalRelationId};
use crate::plan::{ProjectionTarget, QueryBlockInput, QueryBlockPlan};
use crate::semantics::aggregates::exprs_match_with_control;
use crate::semantics::sets::{
    validation::expression_may_return_set_with_control, GroupSetProjectionPlan, SetFunctionCatalog,
};
use crate::{FunctionTypeResolver, RowSchema, SQLError, SQLParam, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

/// The physical projection takes its expressions from the original input. Aggregation reads the independently owned block with internal column references.
pub struct GroupedSetProjection<'a> {
    pub statement: Produced<Box<QueryBlockPlan>>,
    inputs: Produced<Vec<&'a ScalarExpr>>,
    relation: InternalRelationId,
}

impl<'a> GroupedSetProjection<'a> {
    pub fn projections(
        &self,
    ) -> impl ExactSizeIterator<Item = (InternalColumnRef, &'a ScalarExpr)> + '_ {
        self.inputs
            .iter()
            .enumerate()
            .map(|(i, expr)| (self.relation.column(i), *expr))
    }
}

fn position(
    inputs: &[&ScalarExpr],
    mut matches: impl FnMut(&ScalarExpr) -> Result<bool, SQLError>,
) -> Result<Option<usize>, SQLError> {
    for (i, expression) in inputs.iter().enumerate() {
        if matches(expression)? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

pub fn prepare_group_set_projection_with_control<'a>(
    catalog: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    statement: &'a QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<GroupedSetProjection<'a>>, SQLError> {
    QueryBlockInput::complete(statement)
        .prepare_group_set_projection(catalog, resolver, schema, params, control)
}

impl<'a> QueryBlockInput<'a> {
    /// Bind grouped set expressions to a physical projection, borrowing the original arguments.
    pub fn prepare_group_set_projection(
        self,
        catalog: &dyn SetFunctionCatalog,
        resolver: &dyn FunctionTypeResolver,
        schema: &RowSchema,
        params: &[SQLParam],
        control: &ProductionControl<'_>,
    ) -> Result<Option<GroupedSetProjection<'a>>, SQLError> {
        control.check()?;
        let statement = self.block;
        let mut inputs = ProductionVec::new(*control);
        for slot in group_slots(statement) {
            let expression = slot.in_block(statement).expect("grouping input slot");
            if expression_may_return_set_with_control(
                catalog, resolver, expression, schema, params, control,
            )? && position(&inputs, |stored| {
                exprs_match_with_control(stored, expression, control)
            })?
            .is_none()
            {
                inputs.push_copy(expression)?;
            }
        }
        if inputs.is_empty() {
            return Ok(None);
        }
        let relation = InternalRelationId::allocate();
        let mut preparation = Preparation::new(self, *control);
        for slot in group_slots(statement).chain(output_slots(statement)) {
            preparation.rewrite_set_input(slot, &mut |node| {
                Ok(position(&inputs, |stored| {
                    exprs_match_with_control(node, stored, control)
                })?
                .map(|index| {
                    ScalarExpr::InternalColumn(relation.column(index)).copy_for_rewrite(control)
                })
                .transpose()?)
            })?;
        }
        Ok(Some(GroupedSetProjection {
            statement: preparation
                .finish()?
                .expect("selected grouped set expression"),
            inputs: inputs.finish()?,
            relation,
        }))
    }
}

/// Produce an independent projection list for callers using ordinary SQL plans.
pub fn prepare_group_set_projection(
    catalog: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    statement: &QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<Option<GroupSetProjectionPlan>, SQLError> {
    let Some(plan) = prepare_group_set_projection_with_control(
        catalog,
        resolver,
        statement,
        schema,
        params,
        &ProductionControl::uncontrolled(),
    )?
    else {
        return Ok(None);
    };
    let projections = plan
        .projections()
        .map(|(column, expr)| (ProjectionTarget::Internal(column), expr.clone()))
        .collect();
    Ok(Some(GroupSetProjectionPlan {
        statement: *plan
            .statement
            .into_uncontrolled()
            .expect("ordinary grouped set projection"),
        projections,
    }))
}
