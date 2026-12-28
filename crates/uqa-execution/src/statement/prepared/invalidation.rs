//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve actual catalog publication events across transaction and savepoint completion. Restoring an older definition cannot erase the invalidation that its intervening publication caused.

use std::collections::BTreeSet;
use uqa_sql::prepared::{dependencies::PreparedAnalysisDependencies, entry::PreparedStatementPlan};

/// Changes to executable dependencies, such as domain constraints, preserve already-read input constants but require a fresh executable plan.
pub fn invalidate_execution_plans<'a>(
    entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
) {
    for entry in entries {
        if !entry.has_tracked_executable_dependencies() {
            entry.invalidate_executable();
        }
    }
}

pub fn invalidate_execution_plans_with_routines<'a>(
    entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
    routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
) {
    invalidate_execution_plans(entries);
    routines.invalidate_execution_plans();
}

/// Both DISCARD PLANS and DISCARD ALL invalidate prepared statements, routine
/// expressions and the conversions retained by the session's PL/pgSQL runtime.
pub fn discard_session_plans<'a>(
    entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
    routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
) {
    PreparedCatalogChange::GlobalCatalog.invalidate_with_routines(entries, routines);
    routines.casts.clear();
}

/// Registry publication distinguishes executable definitions from builtin ACL tuples. Surviving calls check their ACL at execution initialization; already-folded calls have no remaining execution permission dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogRegistryChange {
    Definitions,
    BuiltinRoutinePrivileges,
    /// A surviving domain coercion reads its checks when invoked. A removed check could not have been assumed absent by a currently valid folded plan.
    DomainConstraintRemoval,
}

impl CatalogRegistryChange {
    pub fn invalidate_with_routines<'a>(
        self,
        entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
        routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
    ) {
        if self == Self::Definitions {
            invalidate_execution_plans_with_routines(entries, routines);
        }
    }

    pub fn invalidate<'a>(self, entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>) {
        if self == Self::Definitions {
            invalidate_execution_plans(entries);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreparedCatalogChange {
    Relation(u32),
    Routine([u8; 16]),
    GlobalCatalog,
}

impl PreparedCatalogChange {
    pub fn invalidate_with_routines<'a>(
        self,
        entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
        routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
    ) {
        self.invalidate(entries);
        routines.invalidate(|dependencies| self.affects(dependencies));
    }

    fn affects(self, dependencies: &PreparedAnalysisDependencies) -> bool {
        match self {
            Self::Relation(oid) => dependencies.relations.contains(&oid),
            Self::Routine(identity) => dependencies.routines.contains(&identity),
            Self::GlobalCatalog => true,
        }
    }

    pub fn invalidate<'a>(self, entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>) {
        for entry in entries {
            if self.affects(&entry.dependencies) {
                entry.invalidate();
            }
        }
    }
}

/// A savepoint boundary inside one frame's catalog change log.
#[derive(Clone, Copy, Debug)]
pub struct PreparedInvalidationMark(usize);

/// One deduplicated set per live savepoint level. Repeated mutations of an object retain one identity per level; rollback discards only the levels it undoes.
#[derive(Default)]
pub struct PreparedInvalidationLog {
    levels: Vec<Level>,
}

#[derive(Default)]
struct Level {
    analysis: BTreeSet<PreparedCatalogChange>,
    /// Plans built under a private definition must be retired if the
    /// definition is undone. Commit keeps those executable plans valid.
    replan_on_undo: bool,
}

impl uqa_core::memory::ObserveAllocations for PreparedInvalidationLog {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> std::result::Result<(), uqa_core::ValueRetentionError> {
        // Catalog changes are fixed-size identities. The standard set does not expose its node capacity.
        observer.buffer::<Level>(self.levels.len(), self.levels.capacity())
    }
}

impl PreparedInvalidationLog {
    pub fn invalidate_with_routines<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
        routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
    ) {
        self.invalidate(entries);
        routines.invalidate(|dependencies| self.affects(dependencies));
    }

    fn current(&mut self) -> &mut Level {
        if self.levels.is_empty() {
            self.levels.push(Level::default());
        }
        self.levels
            .last_mut()
            .expect("invalidation log has a current level")
    }

    /// Restoring a removed domain check also reinstates an executable
    /// dependency. Builtin ACL checks are performed on every invocation.
    pub fn record_registry(&mut self, change: CatalogRegistryChange) {
        match change {
            CatalogRegistryChange::Definitions | CatalogRegistryChange::DomainConstraintRemoval => {
                self.current().replan_on_undo = true;
            }
            CatalogRegistryChange::BuiltinRoutinePrivileges => {}
        }
    }

    pub fn undo_with_routines<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
        routines: &crate::routines::invocation::bodies::SessionRoutineBodies,
    ) {
        if self.levels.iter().any(|level| level.replan_on_undo) {
            self.apply(entries, true);
            routines.invalidate_execution_plans();
            routines.invalidate(|dependencies| self.affects(dependencies));
        } else {
            self.invalidate_with_routines(entries, routines);
        }
    }

    pub fn record(&mut self, change: PreparedCatalogChange) {
        let level = &mut self.current().analysis;
        if level.contains(&PreparedCatalogChange::GlobalCatalog) {
            return;
        }
        if change == PreparedCatalogChange::GlobalCatalog {
            level.clear();
        }
        level.insert(change);
    }

    pub fn mark(&mut self) -> PreparedInvalidationMark {
        self.current();
        let mark = PreparedInvalidationMark(self.levels.len());
        self.levels.push(Level::default());
        mark
    }

    pub fn release(&mut self, mark: PreparedInvalidationMark) {
        let released = Self {
            levels: self.levels.split_off(mark.0),
        };
        self.append(released);
    }

    /// Return events to resend after undo, retaining the named savepoint with a fresh empty level. A statement prepared after the original mutation must also see the undo invalidation.
    pub fn rollback_to(&mut self, mark: PreparedInvalidationMark) -> Self {
        let undone = Self {
            levels: self.levels.split_off(mark.0),
        };
        self.levels.push(Level::default());
        undone
    }

    pub fn append(&mut self, other: Self) {
        for level in other.levels {
            self.current().replan_on_undo |= level.replan_on_undo;
            for change in level.analysis {
                self.record(change);
            }
        }
    }

    pub fn invalidate<'a>(&self, entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>) {
        self.apply(entries, false);
    }

    fn apply<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a mut PreparedStatementPlan>,
        replan: bool,
    ) {
        for entry in entries {
            if self.affects(&entry.dependencies) {
                entry.invalidate();
            } else if replan {
                invalidate_execution_plans([entry]);
            }
        }
    }

    fn affects(&self, dependencies: &PreparedAnalysisDependencies) -> bool {
        self.levels
            .iter()
            .flat_map(|level| &level.analysis)
            .any(|change| change.affects(dependencies))
    }
}

#[cfg(test)]
mod tests;
