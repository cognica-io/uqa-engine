//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow each resource from the connection that owns it. Portal registrations outlive temporary movement of their executor during a fetch.

use crate::state::{RuntimeParameterValue, SessionContext};
use crate::{SessionPortalData, SessionPortalRestart, SessionPortalState};
use std::sync::atomic::Ordering;
use uqa_core::memory::{
    AllocationObserver, AllocationUsage, ObserveAllocations, ProductionControl,
};
use uqa_core::ValueRetentionError;
use uqa_execution::catalog::backend_memory::{
    BackendMemoryContexts, BackendMemorySnapshot, ContextAllocations, MemoryContextKind,
};
use uqa_sql::SQLError;

impl SessionContext {
    pub(crate) fn backend_memory_contexts(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<BackendMemorySnapshot, SQLError> {
        let mut root = ContextAllocations::block(self);
        let (statement_cache, configuration, mut settings) = {
            let state = self.state.read();
            let [authorization, path, scopes, settings, notifications, statements] =
                AllocationUsage::measure_parts(
                    [
                        &state.authorization,
                        &state.search_path,
                        &state.parameter_scopes,
                        &state.session_vars,
                        &state.listened_channels,
                        &state.sql_statement_cache,
                    ],
                    control,
                )?;
            root.include(authorization.into())?;
            root.include(notifications.into())?;
            let mut configuration: ContextAllocations = path.into();
            configuration.include(scopes.into())?;
            (
                ContextAllocations::from(statements),
                configuration,
                ContextAllocations::from(settings),
            )
        };
        let active = self.statement_started_at_micros.load(Ordering::Relaxed) != 0;
        let query = ContextAllocations::measure(&self.command_activity.lock().query, control)?;
        if !active {
            root.include(query)?;
        }
        let mut tree = BackendMemoryContexts::new(root, *control)?;
        let top = BackendMemoryContexts::ROOT;
        let parameters = tree.child(top, MemoryContextKind::Parameters, None, configuration)?;
        settings.include(ContextAllocations::measure(
            &*self.parameters.lock(),
            control,
        )?)?;
        tree.child(
            parameters,
            MemoryContextKind::ParameterIndex,
            None,
            settings,
        )?;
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
        {
            let prepared = self.prepared.read();
            let mut allocations = statement_cache;
            allocations.include(ContextAllocations::map_index(&prepared, control)?)?;
            let cache = tree.child(top, MemoryContextKind::Cache, None, allocations)?;
            for plan in prepared.values() {
                let identifier = plan.source_sql.as_ref().map(|sql| sql.as_str());
                let memory = plan.memory(control)?;
                tree.child(
                    cache,
                    MemoryContextKind::CachedPlanSource,
                    identifier,
                    memory.source.into(),
                )?;
                if let Some(generic) = memory.generic {
                    tree.child(
                        cache,
                        MemoryContextKind::CachedPlan,
                        identifier,
                        generic.into(),
                    )?;
                }
            }
        }
        {
            let transactions = self.transactions.lock();
            if active || !transactions.is_empty() {
                tree.child(
                    top,
                    MemoryContextKind::Transaction,
                    None,
                    ContextAllocations::buffer(&transactions),
                )?;
            }
        }
        // Clearing a portal while holding the session map drops its registration. Acquire the locks in that same order.
        let portals = self.portals.lock();
        let registry = self.portal_registry.read();
        let mut index = registry.memory(control)?;
        index.include(ContextAllocations::map_index(&portals, control)?)?;
        let parent = tree.child(top, MemoryContextKind::Portals, None, index)?;
        let current = uqa_execution::statement::portal::ActivePortal::current();
        let mut running_portal = None;
        for metadata in registry.cursors() {
            let portal = tree.child(
                parent,
                MemoryContextKind::Portal,
                Some(&metadata.name),
                ContextAllocations::measure(&metadata, control)?,
            )?;
            if current.is_cursor(&metadata) {
                running_portal = Some(portal);
            } else if let Some(executor) = portals.get(&metadata.name) {
                tree.child(
                    portal,
                    MemoryContextKind::Executor,
                    None,
                    ContextAllocations::measure(executor, control)?,
                )?;
            }
        }
        drop(registry);
        drop(portals);
        let message_portal = active
            .then(|| tree.child(parent, MemoryContextKind::Portal, Some("<unnamed>"), query))
            .transpose()?;
        if let Some(portal) = running_portal.or(message_portal) {
            let retained =
                uqa_execution::query::sources::retained_source::RetainedRowContext::current();
            let mut executor = ContextAllocations::measure(&retained, control)?;
            executor.include(ContextAllocations::buffer(&self.row_lock_statements.lock()))?;
            tree.child(portal, MemoryContextKind::Executor, None, executor)?;
        }
        tree.finish()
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
        observer.child(&self.query)?;
        observer.child(&self.params)
    }
}

impl ObserveAllocations for SessionPortalState {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.schema)?;
        match &self.data {
            SessionPortalData::Pending {
                query,
                params,
                restart,
                ..
            } => {
                observer.child(query)?;
                observer.child(params)?;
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
