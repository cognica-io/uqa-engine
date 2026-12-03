//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind grouped clauses in SQL analysis order before constructing physical operators.

use super::{
    analyze_distinct_grouping_with_control,
    preparation::{group_slots, output_slots, target_slots, Preparation},
    production::GroupingKey,
    resolve_grouping_expression_reference_with_control,
};
use crate::plan::{OwnedScalarExpr, QueryBlockInput, QueryBlockPlan};
use crate::routines::RoutineResolution;
use crate::semantics::aggregates::exprs_match_with_control;
use crate::{RowSchema, SQLError, SQLParam, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

/// Return a rewritten block only when grouping changes its executable syntax. The published block retains its request memory through physical assembly.
pub fn prepare_grouping_sets_with_control(
    routines: &dyn RoutineResolution,
    statement: &QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Box<QueryBlockPlan>>>, SQLError> {
    QueryBlockInput::complete(statement).prepare_grouping_sets(routines, schema, params, control)
}

impl QueryBlockInput<'_> {
    /// Bind grouping names and identities, capturing this input only on the first rewrite.
    pub fn prepare_grouping_sets(
        self,
        routines: &dyn RoutineResolution,
        schema: &RowSchema,
        params: &[SQLParam],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Box<QueryBlockPlan>>>, SQLError> {
        control.check()?;
        let statement = self.block;
        if statement.group_by.is_empty() && statement.grouping_sets.is_empty() {
            return Ok(None);
        }
        let mut prepared = Preparation::new(self, *control);
        for slot in group_slots(statement) {
            let current = prepared.block();
            let original = slot.in_block(current).expect("grouping slot");
            let selected = resolve_grouping_expression_reference_with_control(
                routines,
                original,
                &current.projections,
                schema,
                None,
                params,
                control,
            )?;
            if !std::ptr::eq(original, selected) {
                let replacement = selected.copy_for_rewrite(control)?;
                prepared.replace(slot, replacement)?;
            }
        }

        for slot in group_slots(statement).chain(target_slots(statement)) {
            prepared.rewrite(slot, |_, part| {
                control.check()?;
                let ScalarExpr::Column(name) = part else {
                    return Ok(None);
                };
                let Some(identity) = schema
                    .unqualified_position(name)
                    .and_then(|p| schema.identity(p))
                else {
                    return Ok(None);
                };
                let Some(qualifier) = identity.qualifier() else {
                    return Ok(None);
                };
                Ok(Some(OwnedScalarExpr::column(
                    control.copy_text(identity.column())?,
                    Some(control.copy_text(qualifier)?),
                    control,
                )?))
            })?;
        }

        let mut groups = ProductionVec::new(*control);
        for slot in group_slots(statement) {
            groups.reserve(1)?;
            let expression = slot.in_block(prepared.block()).expect("grouping slot");
            let identity = GroupingKey::new(routines, expression, schema, params, control)?;
            groups.push_produced(control.finish((slot, identity), control.empty_reservation())?)?;
        }
        for slot in output_slots(statement) {
            prepared.rewrite(slot, |block, part| {
                if let Some(group) = GroupingKey::first_match(
                    routines,
                    part,
                    schema,
                    params,
                    control,
                    groups.iter().map(|(slot, key)| (slot, key)),
                )? {
                    let expression = group.in_block(block).expect("grouping slot");
                    if !exprs_match_with_control(part, expression, control)? {
                        return Ok(Some(expression.copy_for_rewrite(control)?));
                    }
                }
                Ok(None)
            })?;
        }
        drop(groups);
        if statement.group_distinct {
            let selection = analyze_distinct_grouping_with_control(
                routines,
                prepared.block(),
                schema,
                None,
                params,
                control,
            )?;
            prepared.apply_grouping(selection)?;
        }
        prepared.finish()
    }
}
