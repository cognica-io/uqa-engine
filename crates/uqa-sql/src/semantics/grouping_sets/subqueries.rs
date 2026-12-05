//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Identify subqueries replaced by grouping variables in analyzed output expressions. Lowering gives separate execution slots to repeated occurrences of the same query.

use super::preparation::{group_slots, output_slots};
use crate::plan::{QueryBlockPlan, QueryPlan};
use crate::{RowSchema, SQLError, ScalarExpr};
use uqa_core::memory::{MemoryBudget, ProductionControl, ProductionVec};
use uqa_core::CancellationToken;

pub(crate) fn visit_grouped_subqueries(
    block: &QueryBlockPlan,
    input: &RowSchema,
    outer: Option<&RowSchema>,
    control: &ProductionControl<'_>,
    mut visit: impl FnMut(&QueryPlan) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    if block.subqueries.is_empty() || (block.group_by.is_empty() && block.grouping_sets.is_empty())
    {
        return Ok(());
    }
    let mut groups = ProductionVec::new(*control);
    for slot in group_slots(block) {
        control.check()?;
        let group = slot.in_block(block).expect("grouping slot");
        if let Some(name) = super::grouping_output_name(group, input, outer) {
            for projection in &block.projections {
                if projection.expr.contains_subquery()
                    && crate::semantics::with_projection_label(projection, control, |label| {
                        Ok(label == name)
                    })?
                {
                    groups.push_copy(&projection.expr)?;
                }
            }
        } else if group.contains_subquery() {
            groups.push_copy(group)?;
        }
    }
    if groups.is_empty() {
        return Ok(());
    }
    for slot in output_slots(block) {
        slot.in_block(block)
            .expect("output slot")
            .try_visit(&mut |part| {
                control.check()?;
                if !part.contains_subquery() {
                    return Ok(false);
                }
                for group in groups.iter() {
                    if same_group_input(part, group, &block.subqueries, control)? {
                        part.try_visit(&mut |node| {
                            control.check()?;
                            if let Some(index) = crate::semantics::subquery_reference(node) {
                                visit(query_at(&block.subqueries, index)?)?;
                            }
                            Ok::<_, SQLError>(true)
                        })?;
                        return Ok(false);
                    }
                }
                Ok::<_, SQLError>(true)
            })?;
    }
    Ok(())
}

fn same_group_input(
    target: &ScalarExpr,
    group: &ScalarExpr,
    queries: &[QueryPlan],
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    if std::ptr::eq(target, group) {
        return Ok(true);
    }
    if std::mem::discriminant(target) != std::mem::discriminant(group) {
        return Ok(false);
    }
    let mut indices = ProductionVec::new(*control);
    target.try_visit_post(&mut |node| {
        control.check()?;
        if let Some(index) = crate::semantics::subquery_reference(node) {
            indices.push_copy(index)?;
        }
        Ok::<_, SQLError>(())
    })?;
    let mut occurrences = indices.iter().copied();
    let mut equal = true;
    let normalized =
        group
            .copy_for_rewrite(control)?
            .remap_query_occurrences(control, &mut |right| {
                let Some(left) = occurrences.next() else {
                    equal = false;
                    return Ok(right);
                };
                if equal && left != right {
                    equal =
                        same_query(query_at(queries, left)?, query_at(queries, right)?, control)?;
                }
                Ok(left)
            })?;
    Ok(equal && occurrences.next().is_none() && &*normalized == target)
}

fn query_at(queries: &[QueryPlan], index: usize) -> Result<&QueryPlan, SQLError> {
    queries
        .get(index)
        .ok_or_else(|| SQLError::Internal("invalid grouped subquery index".into()))
}

/// Compare the stored syntax streams. Both readers fill each window until their input ends.
fn same_query(
    left: &QueryPlan,
    right: &QueryPlan,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let memory = control
        .budget()
        .cloned()
        .unwrap_or_else(|| MemoryBudget::new(usize::MAX));
    let token = CancellationToken::new();
    let mut left = left.image_reader(&memory, &token)?;
    let mut right = right.image_reader(&memory, &token)?;
    let mut left_bytes = [0; 256];
    let mut right_bytes = [0; 256];
    loop {
        control.check()?;
        let count = left.read(&mut left_bytes)?;
        if right.read(&mut right_bytes)? != count || left_bytes[..count] != right_bytes[..count] {
            return Ok(false);
        }
        if count == 0 {
            return Ok(true);
        }
    }
}
