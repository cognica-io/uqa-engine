//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar-query compaction keeps the existing remapping algorithm and retires child owners with their inputs.

use super::{
    memory::{Folding, RewriteFields, RewriteMemory},
    MutableCommandPlan, MutableQueryPlan,
};
use crate::{
    catalog::work::{self, Work},
    plan::{
        retirement::construction::{Context, Retirement},
        subqueries, QueryPlan,
    },
    SQLError,
};
use uqa_core::memory::ProductionControl;

pub(in crate::plan::mutable) mod nodes;
mod owner;
mod transfer;
pub use nodes::ScalarArenaTransform;
pub use owner::ScalarQueryArena;

impl MutableQueryPlan {
    pub(super) async fn prune_subqueries_from<W: Work + Send>(
        &mut self,
        control: &ProductionControl<'_>,
        retirement: Option<&Context>,
        work: &mut W,
    ) -> Result<(), SQLError> {
        self.assert_owner(control);
        control.check()?;
        if subqueries::query_arena(&mut self.query.root).is_empty() {
            return Ok(());
        }
        crate::construction::retain_with(*control, || async {
            let Some(mut remap) =
                subqueries::prepare_query_from(&self.query, *control, work).await?
            else {
                return Ok(());
            };
            let mut retirement = retirement
                .map(|context| context.prepare_retirement(control))
                .transpose()?;
            subqueries::rewrite_query_from(&mut self.query, &remap, control, work).await?;
            compact(
                subqueries::query_arena(&mut self.query.root),
                self.memory.as_mut().map(query_fields),
                &|index| remap.keep(index),
                retirement.as_mut(),
                Some(control),
                work,
            )
            .await?;
            remap.retire_from(work).await
        })?
        .await
    }

    /// Compact the local scalar-query arena through SQL's existing namespace-aware remapping. Unreachable child payloads release before their constructor records, while the original arena capacity remains owned by the parent.
    pub fn prune_subqueries(self, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        self.prune_subqueries_with_workspace(control, control)
    }

    /// Charge the slot-remapping workspace to the operation while compacting the original query and its constructor records in place.
    pub fn prune_subqueries_with_workspace(
        mut self,
        storage: &ProductionControl<'_>,
        workspace: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        self.assert_owner(storage);
        storage.check()?;
        let fields = self.memory.as_mut().map(query_fields);
        super::super::subqueries::prune_query_with_retention(
            &mut self.query,
            *workspace,
            |arena, keep| {
                work::inline(compact(arena, fields, keep, None, None, &mut ()))
                    .expect("immediate compaction has no fallible commit operation");
            },
        )?;
        Ok(self)
    }
}

async fn compact<W: Work, K: Fn(usize) -> bool + ?Sized>(
    arena: &mut Vec<QueryPlan>,
    mut fields: Option<&mut RewriteFields>,
    keep: &K,
    retirement: Option<&mut Retirement>,
    control: Option<&ProductionControl<'_>>,
    work: &mut W,
) -> Result<(), SQLError> {
    let mut retained = 0;
    for index in 0..arena.len() {
        if let Some(control) = control {
            control.check()?;
        }
        work.checkpoint().await?;
        if let Some(control) = control {
            control.check()?;
        }
        if keep(index) {
            arena.swap(retained, index);
            if let Some(fields) = &mut fields {
                fields.swap(retained, index);
            }
            retained += 1;
        }
    }
    if let Some(retirement) = retirement {
        let control = control.expect("admitted private query retirement");
        while arena.len() > retained {
            retirement.query(arena.pop().expect("discarded query"));
            retirement.retire_from(control, work).await?;
        }
    } else {
        arena.truncate(retained);
    }
    if let Some(fields) = fields {
        while fields.len() > retained {
            if let Some(control) = control {
                control.check()?;
            }
            work.checkpoint().await?;
            if let Some(control) = control {
                control.check()?;
            }
            if let Some(memory) = fields.pop().expect("discarded constructor").memory.take() {
                Folding::new(memory).retire_from(control, work).await?;
            }
        }
    }
    Ok(())
}

impl MutableCommandPlan {
    /// Compact a mutation's scalar-query arena using its existing source-then-expression namespace remapping. Command CTEs and retained source queries keep their independent owners.
    pub fn prune_subqueries(self, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        self.prune_subqueries_with_workspace(control, control)
    }

    /// Compact the original command arena while charging remapping to the current operation.
    pub fn prune_subqueries_with_workspace(
        mut self,
        storage: &ProductionControl<'_>,
        workspace: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        self.assert_owner(storage);
        storage.check()?;
        workspace.check()?;
        if self.command.scalar_subqueries().is_empty() {
            return Ok(self);
        }
        let fields = self.memory.as_mut().map(|memory| {
            let arena = memory
                .field_mut("value0")
                .as_mut()
                .expect("mutation body")
                .field_mut("subqueries")
                .as_mut()
                .expect("mutation arena");
            match arena {
                RewriteMemory::Fields { fields, .. } => fields,
                RewriteMemory::Scalar(_) | RewriteMemory::Scalars { .. } => {
                    unreachable!("query arena constructor")
                }
            }
        });
        super::super::subqueries::prune_command_with_retention(
            &mut self.command,
            *workspace,
            |arena, keep| {
                work::inline(compact(arena, fields, keep, None, None, &mut ()))
                    .expect("immediate compaction has no fallible commit operation");
            },
        )?;
        Ok(self)
    }
}

pub(super) fn query_memory(memory: &mut RewriteMemory) -> &mut Option<RewriteMemory> {
    let root = memory.field_mut("root").as_mut().expect("query root");
    let block = match root {
        RewriteMemory::Fields { fields, .. } => fields.iter().any(|field| field.name == "block"),
        RewriteMemory::Scalar(_) | RewriteMemory::Scalars { .. } => {
            unreachable!("query root constructor")
        }
    };
    let root = if block {
        root.field_mut("block").as_mut().expect("query block")
    } else {
        root
    };
    root.field_mut("subqueries")
}

pub(super) fn query_fields(memory: &mut RewriteMemory) -> &mut RewriteFields {
    match query_memory(memory).as_mut().expect("scalar query arena") {
        RewriteMemory::Fields { fields, .. } => fields,
        RewriteMemory::Scalar(_) | RewriteMemory::Scalars { .. } => {
            unreachable!("query arena constructor")
        }
    }
}

#[cfg(test)]
mod tests;
