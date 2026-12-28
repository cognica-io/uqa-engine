//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admit row-lock target syntax, selection scratch and independently retained resolved names.

use super::{
    leaf_validation::{collect_source_leaves, reject_unusable_lock_leaf, LockLeaf, LockLeafKind},
    validate_lock_relation_aliases, CTEScope, LockStrength, LockWait, LockingClause,
    RelationPersistence, ResolvedRowLock, RowLockContext, SQLError, SQLParam, ScalarExpr,
    SourcePlan,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

use uqa_sql::semantics::locking::RowLockMark;

type LockAssignment = Option<RowLockMark>;

pub fn resolve_row_locks<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    from: &SourcePlan,
    locking: &[LockingClause],
    predicate: Option<&ScalarExpr>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Produced<Vec<ResolvedRowLock>>, SQLError> {
    let marks = resolve_marks(context, from, locking, predicate, params, ctes)?;
    validate_access(marks.forbidden)?;
    Ok(marks.targets)
}

pub(super) fn validate_access(forbidden: Option<LockStrength>) -> Result<(), SQLError> {
    if let Some(strength) = forbidden {
        return Err(uqa_sql::semantics::effects::read_only::read_only_error(
            &format!("SELECT {}", strength.sql_name()),
        ));
    }
    Ok(())
}

pub(super) struct ResolvedMarks {
    pub(super) targets: Produced<Vec<ResolvedRowLock>>,
    pub(super) first: Option<LockStrength>,
    pub(super) locks_rows: bool,
    pub(super) forbidden: Option<LockStrength>,
}

pub(super) fn resolve_marks<S: Clone + Send + Sync + 'static>(
    context: RowLockContext<'_, S>,
    from: &SourcePlan,
    locking: &[LockingClause],
    predicate: Option<&ScalarExpr>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<ResolvedMarks, SQLError> {
    let resources = context.scopes.production_resources()?;
    let control = resources.control();
    control.check()?;
    let mut resolved = ProductionVec::new(control);
    if locking.is_empty() {
        return Ok(ResolvedMarks {
            targets: resolved.finish()?,
            first: None,
            locks_rows: false,
            forbidden: None,
        });
    }
    let effective_from = super::null_rejection::reduce_null_rejected_outer_joins(
        context,
        from.copy_for_rewrite(&control)?,
        predicate,
        params,
        ctes,
        &control,
    )?;
    validate_lock_relation_aliases(&effective_from, locking)?;
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution_with_control(&control)?;
    let sources = collect_source_leaves(
        &effective_from,
        false,
        &catalog,
        &resolution,
        ctes,
        &control,
    )?;
    let (assigned, first) = select_targets(&sources, locking, &control)?;
    let mut locks_rows = false;
    let mut forbidden = None;
    let read_only = context.session.current_transaction_is_read_only();
    for (source, assignment) in sources.iter().zip(assigned.iter()) {
        let Some(RowLockMark { strength, wait }) = *assignment else {
            continue;
        };
        reject_unusable_lock_leaf(context, source, strength, &control)?;
        if source.kind.carries_row_identity() {
            // A mark on a derived table propagates into its query. Only the
            // marked inputs of that query can lock physical rows.
            if !matches!(source.kind, LockLeafKind::Subquery(_)) {
                locks_rows = true;
                if read_only && forbidden.is_none() {
                    let storage = &*source.storage_name;
                    let persistence =
                        context
                            .catalog
                            .table_persistence(storage)
                            .map_err(|error| {
                                SQLError::Internal(format!(
                                    "resolve row-lock target `{storage}`: {error}"
                                ))
                            })?;
                    if persistence != Some(RelationPersistence::Temporary) {
                        forbidden = first;
                    }
                }
            }
            resolved.push_produced(retain_target(source, strength, wait, &control)?)?;
        }
    }
    Ok(ResolvedMarks {
        targets: resolved.finish()?,
        first,
        locks_rows,
        forbidden,
    })
}

impl uqa_sql::semantics::locking::RowLockTarget for LockLeaf<'_> {
    fn implicitly_lockable(&self) -> bool {
        self.kind.implicitly_lockable()
    }

    fn matches_relation(&self, relation: &str) -> bool {
        self.names.iter().flatten().any(|name| *name == relation)
    }
}

fn select_targets(
    sources: &[LockLeaf<'_>],
    locking: &[LockingClause],
    control: &ProductionControl<'_>,
) -> Result<(Produced<Vec<LockAssignment>>, Option<LockStrength>), SQLError> {
    let mut assigned: ProductionVec<'_, LockAssignment> = ProductionVec::new(*control);
    assigned.reserve(sources.len())?;
    for _ in sources {
        assigned.push_copy(None)?;
    }
    let mut first = None;
    for clause in locking {
        clause.try_visit_targets(sources, control, |index| {
            first.get_or_insert(index);
            clause.apply_to(&mut assigned.as_mut_slice()[index]);
            Ok(())
        })?;
    }
    // Row marks keep the order of first selection even when a later clause
    // upgrades one relation. Physical locking still follows source order.
    let first = first.and_then(|i| assigned[i].map(|mark| mark.strength));
    Ok((assigned.finish()?, first))
}

fn retain_target(
    source: &LockLeaf<'_>,
    strength: LockStrength,
    wait: LockWait,
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedRowLock>, SQLError> {
    let qualifier = control.copy_text(source.qualifier)?;
    let storage_name = control.copy_text(&source.storage_name)?;
    let display_name = control.copy_text(source.display_name)?;
    let (qualifier, first) = qualifier.into_parts();
    let (storage_name, second) = storage_name.into_parts();
    let (display_name, third) = display_name.into_parts();
    Ok(control.finish(
        ResolvedRowLock {
            qualifier,
            storage_name,
            display_name,
            strength,
            wait,
            identity_source: source.kind.is_identity_source(),
        },
        control.combine(control.combine(first, second), third),
    )?)
}

#[cfg(test)]
mod tests;
