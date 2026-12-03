//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind grouped clauses in SQL analysis order before constructing physical operators.

use super::{
    analyze_distinct_grouping_with_control, preparation::Preparation, production::GroupingKey,
    resolve_grouping_expression_reference_with_control,
};
use crate::binding::ExecutionQueryBlock;
use crate::plan::{OwnedScalarExpr, QueryBlockPlan, QueryScalarSlot};
use crate::routines::RoutineResolution;
use crate::semantics::aggregates::exprs_match_with_control;
use crate::{RowSchema, SQLError, SQLParam, ScalarExpr};
use uqa_core::memory::{ProductionControl, ProductionVec};

fn group_slots(block: &QueryBlockPlan) -> impl Iterator<Item = QueryScalarSlot> + '_ {
    (0..block.group_by.len())
        .map(QueryScalarSlot::GroupBy)
        .chain(
            block
                .grouping_sets
                .iter()
                .enumerate()
                .flat_map(|(set, items)| {
                    (0..items.len())
                        .map(move |expression| QueryScalarSlot::GroupingSet { set, expression })
                }),
        )
}

/// Return the original block until grouping changes its executable syntax. A changed block retains its request memory through physical assembly.
pub fn prepare_grouping_sets_with_control<'a>(
    routines: &dyn RoutineResolution,
    statement: &'a QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<ExecutionQueryBlock<'a>, SQLError> {
    control.check()?;
    if statement.group_by.is_empty() && statement.grouping_sets.is_empty() {
        return Ok(ExecutionQueryBlock::borrowed(statement));
    }
    let mut prepared = Preparation::new(statement, *control);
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

    let targets = || {
        (0..statement.projections.len())
            .map(QueryScalarSlot::Projection)
            .chain(statement.having.as_ref().map(|_| QueryScalarSlot::Having))
    };
    for slot in group_slots(statement).chain(targets()) {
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
    for slot in targets()
        .chain((0..statement.order_by.len()).map(QueryScalarSlot::OrderBy))
        .chain((0..statement.distinct_on.len()).map(QueryScalarSlot::DistinctOn))
    {
        prepared.rewrite(slot, |block, part| {
            let identity = GroupingKey::new(routines, part, schema, params, control)?;
            for (group, key) in groups.iter() {
                if !key.matches(&identity, control)? {
                    continue;
                }
                let expression = group.in_block(block).expect("grouping slot");
                if !exprs_match_with_control(part, expression, control)? {
                    return Ok(Some(expression.copy_for_rewrite(control)?));
                }
                break;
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
