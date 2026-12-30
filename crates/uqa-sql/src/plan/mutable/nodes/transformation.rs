//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete query transformation follows the existing CTE, source, scalar and child-query order without moving selected syntax before its callback.

use super::{
    Field, MutableQueryPlan, QueryPlan, RelationalPlan, RewriteMemory, SQLError, SourcePlan,
    Sources,
};
use crate::construction::Stack;
use crate::plan::mutable::arenas::query_fields;
use crate::plan::subqueries::query_arena;
use crate::plan::{CTEPlan, CTEPlanBody, ScalarNodeTransform};
use input::{checkpoint, Immediate, Input};
use uqa_core::memory::ProductionControl;
pub(in crate::plan::mutable) mod input;

pub(in crate::plan::mutable) fn transform_query(
    query: &mut QueryPlan,
    memory: Option<&mut RewriteMemory>,
    control: &ProductionControl<'_>,
    transform: &mut ScalarNodeTransform<'_>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(query_from(
        query,
        memory,
        control,
        &mut Immediate::new(transform),
    ))
}

impl MutableQueryPlan {
    pub fn transform_scalar_nodes(
        mut self,
        control: &ProductionControl<'_>,
        transform: &mut ScalarNodeTransform<'_>,
    ) -> Result<Self, SQLError> {
        self.assert_owner(control);
        control.check()?;
        transform_query(&mut self.query, self.memory.as_mut(), control, transform)?;
        Ok(self)
    }
}

// Scalar queries occupy disjoint slots. Keep their original addresses and
// suspend only siblings. A last child inherits the remaining exit checkpoints.
pub(in crate::plan::mutable) async fn query_from<'q, I: Input>(
    mut query: &'q mut QueryPlan,
    mut memory: Option<&'q mut RewriteMemory>,
    control: &ProductionControl<'_>,
    input: &mut I,
) -> Result<(), SQLError> {
    let mut pending: Stack<_> = Stack::new(*control);
    let mut ancestors = 0usize;
    loop {
        query_level(query, memory.as_deref_mut(), control, input).await?;
        let mut children = scalar_inputs(query, memory);
        loop {
            if let Some(child) = children.next() {
                if children.len() == 0 {
                    ancestors += 1;
                } else {
                    pending.push((children, ancestors))?;
                    ancestors = 0;
                }
                (query, memory) = child;
                break;
            }
            for _ in 0..=ancestors {
                checkpoint(control, input).await?;
            }
            let Some((siblings, depth)) = pending.pop() else {
                return Ok(());
            };
            children = siblings;
            ancestors = depth;
        }
    }
}

fn scalar_inputs<'q>(
    query: &'q mut QueryPlan,
    memory: Option<&'q mut RewriteMemory>,
) -> impl ExactSizeIterator<Item = (&'q mut QueryPlan, Option<&'q mut RewriteMemory>)> {
    let queries = query_arena(&mut query.root);
    let mut owners = memory.map(|memory| query_fields(memory).iter_mut());
    debug_assert!(owners
        .as_ref()
        .is_none_or(|items| items.len() == queries.len()));
    queries.iter_mut().map(move |child| {
        let owner = owners.as_mut().and_then(|items| {
            items
                .next()
                .expect("scalar query owner")
                .memory
                .as_mut()
                .expect("scalar query item")
                .field_mut("query")
                .as_mut()
        });
        (child, owner)
    })
}

async fn query_level<I: Input>(
    query: &mut QueryPlan,
    mut memory: Option<&mut RewriteMemory>,
    control: &ProductionControl<'_>,
    input: &mut I,
) -> Result<(), SQLError> {
    checkpoint(control, input).await?;
    ctes_from(
        &mut query.ctes,
        memory
            .as_mut()
            .map(|memory| memory.field_mut("ctes").as_mut().expect("CTE vector")),
        control,
        input,
    )
    .await?;
    match &mut query.root {
        RelationalPlan::QueryBlock(block) => {
            for pending in &mut block.deferred_outer_rewrites {
                input.deferred(pending, control)?.await?;
            }
            if let Some(source) = &mut block.from {
                let memory = memory
                    .as_mut()
                    .map(|memory| super::super::sources::query_source_memory(memory));
                input.source(source, memory, control)?.await?;
            }
        }
        RelationalPlan::SetOp { left, right, .. } => {
            input
                .query(
                    left,
                    memory.as_mut().map(|memory| query_child(memory, "left")),
                    control,
                )?
                .await?;
            input
                .query(
                    right,
                    memory.as_mut().map(|memory| query_child(memory, "right")),
                    control,
                )?
                .await?;
        }
        RelationalPlan::Values { .. } => {}
    }
    super::roots::query(
        query,
        memory,
        super::roots::QueryScope::Analysis,
        control,
        input,
    )
    .await
}

fn query_child<'a>(memory: &'a mut RewriteMemory, field: &str) -> &'a mut Option<RewriteMemory> {
    memory
        .field_mut("root")
        .as_mut()
        .expect("query root")
        .field_mut(field)
        .as_mut()
        .expect("query child box")
        .field_mut("query")
}

pub(in crate::plan::mutable) async fn source_from<I: Input>(
    source: &mut SourcePlan,
    memory: Option<&mut RewriteMemory>,
    control: &ProductionControl<'_>,
    input: &mut I,
) -> Result<(), SQLError> {
    let mut sources = Sources::new(source, memory, control)?;
    while let Some(field) = sources.next()? {
        checkpoint(control, input).await?;
        if let Field::Query(body, memory) = field {
            input.query(body, memory, control)?.await?;
        } else {
            field.scalars(control, input).await?;
        }
    }
    Ok(())
}

pub(in crate::plan::mutable) async fn source_children_from<I: Input>(
    source: &mut SourcePlan,
    memory: Option<&mut RewriteMemory>,
    control: &ProductionControl<'_>,
    input: &mut I,
) -> Result<(), SQLError> {
    let mut sources = Sources::new(source, memory, control)?;
    while let Some(field) = sources.next()? {
        checkpoint(control, input).await?;
        if let Field::Query(body, memory) = field {
            input.query(body, memory, control)?.await?;
        }
    }
    Ok(())
}

pub(in crate::plan::mutable) async fn ctes_from<I: Input>(
    ctes: &mut [CTEPlan],
    mut memory: Option<&mut RewriteMemory>,
    control: &ProductionControl<'_>,
    input: &mut I,
) -> Result<(), SQLError> {
    for (index, cte) in ctes.iter_mut().enumerate() {
        checkpoint(control, input).await?;
        let mut item = memory
            .as_mut()
            .map(|memory| memory.item_mut(index).as_mut().expect("CTE item"));
        let body = item
            .as_mut()
            .map(|item| item.field_mut("body").as_mut().expect("CTE body"));
        match &mut cte.body {
            CTEPlanBody::Query(query) => {
                input
                    .query(query, body.map(|body| body.field_mut("query")), control)?
                    .await?;
            }
            CTEPlanBody::Command(command) => {
                input
                    .command(command, body.map(|body| body.field_mut("command")), control)?
                    .await?;
            }
        }
        if let Some(cycle) = &mut cte.cycle {
            let mut cycle_memory =
                item.map(|item| item.field_mut("cycle").as_mut().expect("CTE cycle"));
            let mark = cycle_memory.as_mut().map(|memory| {
                memory
                    .field_mut("mark_value")
                    .as_mut()
                    .expect("cycle mark")
                    .scalar_mut()
            });
            input
                .standalone_scalar(&mut cycle.mark_value, mark, control)
                .await?;
            let default = cycle_memory.as_mut().map(|memory| {
                memory
                    .field_mut("mark_default")
                    .as_mut()
                    .expect("cycle default")
                    .scalar_mut()
            });
            input
                .standalone_scalar(&mut cycle.mark_default, default, control)
                .await?;
        }
    }
    Ok(())
}
