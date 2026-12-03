//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Grouping preparation borrows the input until a scalar or grouping set changes.

use crate::plan::{
    MutableQueryPlan, OwnedScalarExpr, QueryBlockInput, QueryBlockPlan, QueryPlan, QueryScalarSlot,
    RelationalPlan,
};
use crate::semantics::with_projection_label;
use crate::{SQLError, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl};

pub(super) fn group_slots(block: &QueryBlockPlan) -> impl Iterator<Item = QueryScalarSlot> + '_ {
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

pub(super) fn target_slots(block: &QueryBlockPlan) -> impl Iterator<Item = QueryScalarSlot> + '_ {
    (0..block.projections.len())
        .map(QueryScalarSlot::Projection)
        .chain(block.having.as_ref().map(|_| QueryScalarSlot::Having))
}

pub(super) fn output_slots(block: &QueryBlockPlan) -> impl Iterator<Item = QueryScalarSlot> + '_ {
    target_slots(block)
        .chain((0..block.order_by.len()).map(QueryScalarSlot::OrderBy))
        .chain((0..block.distinct_on.len()).map(QueryScalarSlot::DistinctOn))
}

pub(super) struct Preparation<'a, 'c> {
    input: QueryBlockInput<'a>,
    output: Option<MutableQueryPlan>,
    control: ProductionControl<'c>,
}

fn block(query: &QueryPlan) -> &QueryBlockPlan {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!("grouping preparation owns a query block")
    };
    block
}

impl<'a, 'c> Preparation<'a, 'c> {
    pub(super) fn new(input: QueryBlockInput<'a>, control: ProductionControl<'c>) -> Self {
        Self {
            input,
            output: None,
            control,
        }
    }

    pub(super) fn block(&self) -> &QueryBlockPlan {
        self.output
            .as_ref()
            .map_or(self.input.block, |query| block(query))
    }

    fn take_query(&mut self) -> Result<MutableQueryPlan, SQLError> {
        match self.output.take() {
            Some(query) => Ok(query),
            None => self.input.copy_for_rewrite(&self.control),
        }
    }

    pub(super) fn apply_grouping(
        &mut self,
        selection: Produced<super::AnalyzedGroupingSets>,
    ) -> Result<(), SQLError> {
        let query = self
            .take_query()?
            .apply_grouping_selection(selection, &self.control)?;
        self.output = Some(query);
        Ok(())
    }

    pub(super) fn finish(self) -> Result<Option<Produced<Box<QueryBlockPlan>>>, SQLError> {
        let Some(output) = self.output else {
            return Ok(None);
        };
        let (query, memory) = output.finish(&self.control)?.into_parts();
        // The constructor copies only the input block into an empty query shell.
        let RelationalPlan::QueryBlock(block) = query.root else {
            unreachable!("grouping preparation owns a query block")
        };
        Ok(Some(self.control.finish(block, memory)?))
    }

    /// Grouped set outputs keep their original names explicitly, including projections whose scalar is unchanged. Replacement visits the parent first so a matched set expression consumes its whole subtree.
    pub(super) fn rewrite_set_input(
        &mut self,
        slot: QueryScalarSlot,
        replace: &mut impl FnMut(&ScalarExpr) -> Result<Option<OwnedScalarExpr>, SQLError>,
    ) -> Result<(), SQLError> {
        let control = self.control;
        let mut query = self.take_query()?;
        if let QueryScalarSlot::Projection(index) = slot {
            let original = &self.input.block.projections[index];
            if original.alias.is_none() {
                let label = with_projection_label(original, &control, |label| {
                    Ok(control.copy_text(label)?)
                })?;
                query = query.replace_projection_alias(index, Some(label), &control)?;
            }
        }
        self.output = Some(query.map_scalar(slot, &control, |scalar| {
            scalar.replace_nodes(&control, replace)
        })?);
        Ok(())
    }

    pub(super) fn replace(
        &mut self,
        slot: QueryScalarSlot,
        value: OwnedScalarExpr,
    ) -> Result<(), SQLError> {
        self.update_scalar(slot, |_, _| Ok(value))
    }

    fn update_scalar(
        &mut self,
        slot: QueryScalarSlot,
        update: impl FnOnce(&QueryBlockPlan, OwnedScalarExpr) -> Result<OwnedScalarExpr, SQLError>,
    ) -> Result<(), SQLError> {
        let control = self.control;
        let implicit = match slot {
            QueryScalarSlot::Projection(index)
                if self.block().projections[index].alias.is_none() =>
            {
                Some(index)
            }
            _ => None,
        };
        let mut query =
            self.take_query()?
                .map_scalar_with_parent(slot, &control, |parent, scalar| {
                    update(block(parent), scalar)
                })?;
        if let Some(index) = implicit {
            let alias = with_projection_label(
                &self.input.block.projections[index],
                &control,
                |original| {
                    with_projection_label(&block(&query).projections[index], &control, |current| {
                        Ok((original != current)
                            .then(|| control.copy_text(original))
                            .transpose()?)
                    })
                },
            )?;
            if alias.is_some() {
                query = query.replace_projection_alias(index, alias, &control)?;
            }
        }
        self.output = Some(query);
        Ok(())
    }

    /// Each semantic decision runs once. After the first replacement, the owned traversal skips the inspected prefix and presents each remaining parent with its rewritten children.
    pub(super) fn rewrite(
        &mut self,
        slot: QueryScalarSlot,
        mut select: impl FnMut(
            &QueryBlockPlan,
            &ScalarExpr,
        ) -> Result<Option<OwnedScalarExpr>, SQLError>,
    ) -> Result<(), SQLError> {
        let current = self.block();
        let Some(root) = slot.in_block(current) else {
            return Ok(());
        };
        let mut inspected = 0;
        let mut selected = Ok(None);
        let _ = root.try_visit_post(&mut |part| match select(current, part) {
            Ok(None) => {
                inspected += 1;
                Ok(())
            }
            decision => {
                selected =
                    decision.map(|value| value.map(|value| (std::ptr::eq(part, root), value)));
                Err(())
            }
        });
        let Some((at_root, replacement)) = selected? else {
            return Ok(());
        };
        if at_root {
            return self.replace(slot, replacement);
        }
        let control = self.control;
        let mut pending = Some(replacement);
        self.update_scalar(slot, |query, scalar| {
            scalar.transform_nodes(&control, &mut |_, node| {
                if inspected > 0 {
                    inspected -= 1;
                    return Ok(node);
                }
                if let Some(first) = pending.take() {
                    return Ok(first);
                }
                Ok(select(query, &node)?.unwrap_or(node))
            })
        })
    }
}
