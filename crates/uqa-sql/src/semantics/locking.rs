//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL row-lock restrictions, propagation, and mutation lock strength.

use crate::ast::{
    ColumnDef, LockStrength, LockWait, LockingClause, RowLockCause, RowLockProblem,
    TableKeyConstraint,
};
use crate::{ir::observation::Decision, plan::SourceTree};
use crate::{
    plan::{
        locking::ResolvedRowLock, ComputePlan, QueryBlockPlan, QueryPlan, RelationalPlan,
        SourcePlan,
    },
    SQLError,
};
use std::collections::BTreeSet;
use uqa_core::memory::ProductionControl;

pub mod null_rejection;
mod owned;
pub use owned::apply_propagated_view_lock_owned;

fn locking_block(query: &QueryPlan) -> Option<&QueryBlockPlan> {
    match &query.root {
        RelationalPlan::QueryBlock(block) if !block.locking.is_empty() => Some(block),
        _ => None,
    }
}

/// A source exposes the same alias rules during syntax validation and execution.
pub trait RowLockTarget {
    fn implicitly_lockable(&self) -> bool;
    fn matches_relation(&self, relation: &str) -> bool;
}

/// Effective row mark after combining every clause selecting the same input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLockMark {
    pub strength: LockStrength,
    pub wait: LockWait,
}

impl LockingClause {
    /// Merge strength and wait independently, preserving the target's first position.
    pub fn apply_to(&self, slot: &mut Option<RowLockMark>) {
        match slot {
            Some(mark) => {
                mark.strength = mark.strength.max(self.strength);
                mark.wait = mark.wait.max(self.wait);
            }
            None => {
                *slot = Some(RowLockMark {
                    strength: self.strength,
                    wait: self.wait,
                });
            }
        }
    }

    pub(crate) fn validate(&self, control: &ProductionControl<'_>) -> Result<(), SQLError> {
        if let Some(problem) = self.problem {
            return Err(problem.error(self, control));
        }
        Ok(())
    }

    /// Visit explicit targets in OF-list order and implicit targets in source order.
    pub fn try_visit_targets<T: RowLockTarget>(
        &self,
        targets: &[T],
        control: &ProductionControl<'_>,
        mut visit: impl FnMut(usize) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.validate(control)?;
        self.resolve_targets(
            targets,
            || Ok(control.check()?),
            |_, index| {
                visit(index.map_err(|cause| {
                    RowLockProblem {
                        cause,
                        position: None,
                    }
                    .error(self, control)
                })?)
            },
        )
    }

    /// The parser owns the location of a written target. A plan can also
    /// resolve a new target list after a view expands or a CTE is bound.
    pub(crate) fn resolve_targets<T: RowLockTarget, E>(
        &self,
        targets: &[T],
        mut check: impl FnMut() -> Result<(), E>,
        mut visit: impl FnMut(Option<usize>, Result<usize, RowLockCause>) -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        if self.relations.is_empty() {
            for (index, target) in targets.iter().enumerate() {
                check()?;
                if target.implicitly_lockable() {
                    visit(None, Ok(index))?;
                }
            }
            return Ok(());
        }
        for (slot, relation) in self.relations.iter().enumerate() {
            let mut found = false;
            for (index, target) in targets.iter().enumerate() {
                check()?;
                if target.matches_relation(relation) {
                    found = true;
                    visit(Some(slot), Ok(index))?;
                }
            }
            if !found {
                visit(Some(slot), Err(RowLockCause::Missing(slot)))?;
            }
        }
        Ok(())
    }
}

impl RowLockProblem {
    pub(crate) fn error(
        &self,
        clause: &LockingClause,
        control: &ProductionControl<'_>,
    ) -> SQLError {
        let label = clause.strength.sql_name();
        let (state, message) = match self.cause {
            RowLockCause::Missing(slot) => {
                let relation = &clause.relations[slot];
                (
                    "42P01",
                    control.format(format_args!(
                        "relation \"{relation}\" in {label} clause not found in FROM clause"
                    )),
                )
            }
            RowLockCause::Qualified => (
                "42601",
                control.format(format_args!(
                    "{label} must specify unqualified relation names"
                )),
            ),
            RowLockCause::NotAllowedWith(feature) => (
                "0A000",
                control.format(format_args!("{label} is not allowed with {feature}")),
            ),
            RowLockCause::NotAppliedTo(target) => (
                "0A000",
                control.format(format_args!("{label} cannot be applied to {target}")),
            ),
            RowLockCause::Values => (
                "0A000",
                control.copy_text("FOR UPDATE/SHARE cannot be applied to VALUES"),
            ),
        };
        match message
            .map_err(SQLError::from)
            .and_then(|message| SQLError::admit_routine_message(state, message, control))
        {
            Ok(error) => error.at_position(self.position),
            Err(error) => error,
        }
    }
}

fn row_locks(node: SourceTree<'_>) -> Option<&QueryBlockPlan> {
    match node {
        SourceTree::Query(query) => locking_block(query),
        SourceTree::Command(_) | SourceTree::Source(_) => None,
    }
}

fn lock_presence(node: SourceTree<'_>) -> Decision {
    if row_locks(node).is_some() {
        Decision::Stop
    } else {
        Decision::Descend
    }
}

pub fn query_plan_has_row_locks(query: &QueryPlan) -> bool {
    let Ok(found) = SourceTree::Query(query)
        .try_visit(&mut |node| Ok::<_, std::convert::Infallible>(lock_presence(node)));
    found
}

pub fn query_plan_has_row_locks_with_control(
    query: &QueryPlan,
    control: ProductionControl<'_>,
) -> Result<bool, SQLError> {
    SourceTree::Query(query).try_visit_with_control(control, &mut |node| Ok(lock_presence(node)))
}

/// Resolve every marked input before opening a cursor, without evaluating it.
pub fn try_visit_row_locks<'a>(
    query: &'a QueryPlan,
    control: ProductionControl<'_>,
    mut visit: impl FnMut(
        &'a QueryBlockPlan,
        bool,
        &[&'a [crate::plan::CTEPlan]],
    ) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    SourceTree::Query(query).try_visit_scoped(control, |node, ctes| {
        if let Some(block) = row_locks(node) {
            visit(
                block,
                locking_block(query).is_some_and(|root| std::ptr::eq(root, block)),
                ctes,
            )?;
        }
        Ok(Decision::Descend)
    })?;
    Ok(())
}

/// Apply a row mark selected for a stored view to the view plan before execution. Stored view plans are not present when the SQL compiler pushes row marks into derived tables, so runtime expansion must perform the same propagation to ensure an outer `NOWAIT` or `SKIP LOCKED` policy is merged before an inner row mark can block.
pub fn apply_propagated_view_lock(plan: &mut QueryPlan, target: &ResolvedRowLock) {
    apply_propagated_lock_to_relational(&mut plan.root, target.strength, target.wait);
}

fn apply_propagated_lock_to_relational(
    plan: &mut RelationalPlan,
    strength: LockStrength,
    wait: LockWait,
) {
    let RelationalPlan::QueryBlock(block) = plan else {
        return;
    };
    block.locking.push(LockingClause {
        problem: None,
        strength,
        wait,
        relations: Vec::new(),
    });
    if let Some(source) = block.from.as_mut() {
        apply_propagated_lock_to_subqueries(source, strength, wait);
    }
}

fn apply_propagated_lock_to_subqueries(
    source: &mut SourcePlan,
    strength: LockStrength,
    wait: LockWait,
) {
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => {}
        SourcePlan::Join { left, right, .. } => {
            apply_propagated_lock_to_subqueries(left, strength, wait);
            apply_propagated_lock_to_subqueries(right, strength, wait);
        }
        SourcePlan::Subquery { body, .. } => {
            apply_propagated_lock_to_relational(&mut body.root, strength, wait);
        }
        SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. } => {}
    }
}

pub fn validate_locking_block_shape(
    block: &QueryBlockPlan,
    strength: LockStrength,
) -> Result<(), SQLError> {
    let label = strength.sql_name();
    if block.distinct || !block.distinct_on.is_empty() {
        return Err(SQLError::Unsupported(format!(
            "{label} is not allowed with DISTINCT clause"
        )));
    }
    if !block.group_by.is_empty() || !block.grouping_sets.is_empty() {
        return Err(SQLError::Unsupported(format!(
            "{label} is not allowed with GROUP BY clause"
        )));
    }
    if block.having.is_some() {
        return Err(SQLError::Unsupported(format!(
            "{label} is not allowed with HAVING clause"
        )));
    }
    if matches!(block.compute, ComputePlan::Window)
        || block
            .order_by
            .iter()
            .any(|ordering| ordering.expr.contains_window())
    {
        return Err(SQLError::Unsupported(format!(
            "{label} is not allowed with window functions"
        )));
    }
    if matches!(block.compute, ComputePlan::Aggregate) {
        return Err(SQLError::Unsupported(format!(
            "{label} is not allowed with aggregate functions"
        )));
    }
    Ok(())
}

pub fn update_lock_strength(
    keys: &[TableKeyConstraint],
    definitions: &[ColumnDef],
    columns: &[String],
) -> LockStrength {
    let assigned = columns.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let touches_key = keys.iter().any(|constraint| {
        constraint.columns.iter().any(|column| {
            if assigned.contains(column.as_str()) {
                return true;
            }
            let Some(generated) = definitions
                .iter()
                .find(|definition| definition.name == *column)
                .and_then(|definition| definition.generated.as_ref())
            else {
                return false;
            };
            let mut dependencies = BTreeSet::new();
            let expression = crate::plan::ExpressionPlan::lower((*generated.expression).clone());
            !expression.scalar.collect_columns(&mut dependencies)
                || dependencies
                    .iter()
                    .any(|dependency| assigned.contains(dependency.as_str()))
        })
    });
    if touches_key {
        crate::ast::LockStrength::ForUpdate
    } else {
        crate::ast::LockStrength::ForNoKeyUpdate
    }
}
