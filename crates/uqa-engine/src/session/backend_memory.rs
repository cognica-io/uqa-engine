//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow each resource from the connection that owns it. Portal registrations outlive temporary movement of their executor during a fetch.

use crate::state::{RuntimeParameterValue, SessionContext};
use crate::{SessionPortalData, SessionPortalRestart, SessionPortalState};
use std::sync::{atomic::Ordering, Arc};
use uqa_core::memory::{
    AllocationObserver, AllocationUsage, ObserveAllocations, OwnedMap, ProductionControl,
    ProductionVec,
};
use uqa_core::ValueRetentionError;
use uqa_execution::catalog::backend_memory::{
    BackendMemoryContexts, BackendMemorySnapshot, ContextAllocations, MemoryContextId,
    MemoryContextKind,
};
use uqa_execution::query::sources::retained_source::RetainedRowContext;
use uqa_execution::statement::portal::PortalQuery;
use uqa_sql::{catalog::session::CursorMetadata, SQLError};

#[cfg(test)]
mod tests;
mod transactions;

impl SessionContext {
    pub(crate) fn backend_memory_contexts(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<BackendMemorySnapshot, SQLError> {
        let mut root = ContextAllocations::block(self);
        let active = self.statement_started_at_micros.load(Ordering::Relaxed) != 0;
        let query = ContextAllocations::measure(&self.command_activity.lock().query, control)?;
        if !active {
            root.include(query)?;
        }
        let mut tree = BackendMemoryContexts::new(root, *control)?;
        let top = BackendMemoryContexts::ROOT;
        let caches = self.state_memory_contexts(&mut tree, active, control)?;
        if let Some(cache) = self.regex_cache.lock().clone() {
            let cache = cache.memory();
            let index = cache.index();
            if index.allocated_bytes > 0 {
                let parent =
                    tree.child(top, MemoryContextKind::RegexCache, None, (index, 1).into())?;
                for (pattern, usage, blocks) in cache.patterns() {
                    tree.child(
                        parent,
                        MemoryContextKind::RegexPattern,
                        Some(pattern),
                        (usage, blocks).into(),
                    )?;
                }
            }
        }
        let (plans, cache) = {
            let prepared = self.prepared.read();
            let index = ContextAllocations::map_index(&prepared, control)?;
            let cache = tree.child(top, MemoryContextKind::Cache, None, index)?;
            // Every prepared input is immutable and shared. These handles keep it live after the lock is released.
            let mut plans = ProductionVec::new(*control);
            for plan in prepared.values() {
                plans.push_produced(control.finish(plan.clone(), control.empty_reservation())?)?;
            }
            (plans, cache)
        };
        let mut plan_parts = ProductionVec::new(*control);
        for plan in plans.iter() {
            let ident = plan.source_sql.as_ref().map(|sql| sql.as_str());
            let (source, generic) = plan.allocation_parts();
            let source_id = tree.child(
                cache,
                MemoryContextKind::CachedPlanSource,
                ident,
                ContextAllocations::default(),
            )?;
            plan_parts.push_copy((source_id, source))?;
            if let Some(generic) = generic {
                let id = tree.child(
                    cache,
                    MemoryContextKind::CachedPlan,
                    ident,
                    ContextAllocations::default(),
                )?;
                plan_parts.push_copy((id, generic))?;
            }
        }
        // Clearing a portal while holding the session map drops its registration. Acquire the locks in that same order.
        let portals = self.portals.lock();
        let retained = RetainedRowContext::current();
        let portal_owners = self.portal_allocations(
            &mut tree,
            &portals,
            &retained,
            active.then_some(query),
            control,
        )?;
        let owners = plan_parts
            .iter()
            .map(|(id, part)| (*id, part as &dyn ObserveAllocations))
            .chain(portal_owners.owners())
            .chain(std::iter::once((
                cache,
                &caches.current as &dyn ObserveAllocations,
            )))
            .chain(
                caches
                    .saved
                    .iter()
                    .map(|(id, checkpoint)| (*id, checkpoint as &dyn ObserveAllocations)),
            );
        AllocationUsage::measure_each(owners, control, |id, extents| {
            tree.include(id, extents.into())
        })?;
        drop(portal_owners);
        drop(portals);
        tree.finish()
    }

    fn portal_allocations<'session, 'control>(
        &self,
        tree: &mut BackendMemoryContexts<'control>,
        portals: &'session OwnedMap<String, SessionPortalState>,
        retained: &'session RetainedRowContext,
        command: Option<ContextAllocations>,
        control: &ProductionControl<'control>,
    ) -> Result<PortalAllocations<'session, 'control>, SQLError> {
        let top = BackendMemoryContexts::ROOT;
        let registry = self.portal_registry.read();
        tree.child(
            top,
            MemoryContextKind::PortalIndex,
            None,
            registry.memory(control)?,
        )?;
        let parent = tree.child(
            top,
            MemoryContextKind::Portals,
            None,
            ContextAllocations::map_index(portals, control)?,
        )?;
        let current = uqa_execution::statement::portal::ActivePortal::current();
        let mut running_executor = None;
        let mut metadata_owners = ProductionVec::new(*control);
        let mut cursor_queries = ProductionVec::new(*control);
        let mut executors = ProductionVec::new(*control);
        for (metadata, query) in registry.cursors() {
            let portal = tree.child(
                parent,
                MemoryContextKind::Portal,
                Some(&metadata.name),
                ContextAllocations::default(),
            )?;
            let state = portals.get(&metadata.name);
            let active_cursor = current.is_cursor(&metadata);
            let input = query.upgrade();
            if let Some(state) = state {
                executors.push_copy((portal, &state.schema as &dyn ObserveAllocations))?;
            }
            if let Some(SessionPortalData::Indexed(materialized)) = state.map(|state| &state.data) {
                let hold = tree.child(
                    parent,
                    MemoryContextKind::PortalHold,
                    None,
                    ContextAllocations::default(),
                )?;
                executors.push_copy((hold, &materialized.rows as &dyn ObserveAllocations))?;
            } else if active_cursor || state.is_some() || input.is_some() {
                let id = tree.child(
                    portal,
                    MemoryContextKind::Executor,
                    None,
                    ContextAllocations::default(),
                )?;
                if active_cursor {
                    running_executor = Some(id);
                }
                if let Some(state) = state {
                    executors.push_copy((id, &state.data as &dyn ObserveAllocations))?;
                }
                if let Some(input) = input {
                    cursor_queries
                        .push_produced(control.finish((id, input), control.empty_reservation())?)?;
                }
            }
            metadata_owners
                .push_produced(control.finish((portal, metadata), control.empty_reservation())?)?;
        }
        drop(registry);
        let message_portal = command
            .map(|query| tree.child(parent, MemoryContextKind::Portal, Some("<unnamed>"), query))
            .transpose()?;
        let active_executor = match (running_executor, message_portal) {
            (Some(id), _) => Some(id),
            (None, Some(portal)) => Some(tree.child(
                portal,
                MemoryContextKind::Executor,
                None,
                ContextAllocations::default(),
            )?),
            (None, None) => None,
        };
        if let Some(id) = active_executor {
            let locks = ContextAllocations::buffer(&self.row_lock_statements.lock());
            tree.include(id, locks)?;
            executors.push_copy((id, retained as &dyn ObserveAllocations))?;
        }
        Ok(PortalAllocations {
            metadata: metadata_owners,
            queries: cursor_queries,
            executors,
        })
    }
}

struct PortalAllocations<'session, 'control> {
    metadata: ProductionVec<'control, (MemoryContextId, Arc<CursorMetadata>)>,
    queries: ProductionVec<'control, (MemoryContextId, Arc<PortalQuery>)>,
    executors: ProductionVec<'control, (MemoryContextId, &'session dyn ObserveAllocations)>,
}

impl PortalAllocations<'_, '_> {
    fn owners(&self) -> impl Iterator<Item = (MemoryContextId, &dyn ObserveAllocations)> {
        self.metadata
            .iter()
            .map(|(id, cursor)| (*id, cursor as &dyn ObserveAllocations))
            .chain(
                self.queries
                    .iter()
                    .map(|(id, input)| (*id, input as &dyn ObserveAllocations)),
            )
            .chain(self.executors.iter().copied())
    }
}

impl ObserveAllocations for RuntimeParameterValue {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            Self::Setting(value) => observer.child(value),
            Self::SearchPath { setting, path } => {
                observer.child(setting)?;
                observer.child(path)
            }
            Self::Role(role) => observer.child(role),
            Self::SessionAuthorization(role) => observer.child(role),
        }
    }
}

impl ObserveAllocations for SessionPortalRestart {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.query)
    }
}

impl ObserveAllocations for SessionPortalData {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            SessionPortalData::Pending { query, restart, .. } => {
                observer.child(query)?;
                observer.child(restart)
            }
            SessionPortalData::PendingCommand {
                command, params, ..
            } => {
                observer.child(command)?;
                observer.child(params)
            }
            SessionPortalData::Result(result) => observer.child(result),
            SessionPortalData::Indexed(state) => observer.child(&state.rows),
            SessionPortalData::Streaming {
                materialized,
                restart,
                ..
            } => {
                if let Some(state) = materialized {
                    observer.child(&state.rows)?;
                }
                observer.child(restart)
            }
        }
    }
}
