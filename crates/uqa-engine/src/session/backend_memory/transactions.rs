//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Attribute rollback state to its transaction or savepoint while its owning frame is locked. Immutable plan cache checkpoints stay live for the subsequent observation of shared plans.

use super::{BackendMemoryContexts, ContextAllocations, MemoryContextKind, SessionContext};
use crate::statement_cache::StatementCacheCheckpoint;
use crate::{SessionStateSnapshot, TransactionFrame, TransactionSavepoint};
use uqa_core::memory::{
    AllocationObserver, AllocationUsage, ObserveAllocations, ProductionControl, ProductionVec,
};
use uqa_core::ValueRetentionError;
use uqa_execution::catalog::backend_memory::MemoryContextId;
use uqa_sql::SQLError;

pub(super) struct SessionCaches<'a> {
    pub(super) current: StatementCacheCheckpoint,
    pub(super) saved: ProductionVec<'a, (MemoryContextId, StatementCacheCheckpoint)>,
}

impl SessionContext {
    pub(super) fn state_memory_contexts<'a>(
        &self,
        tree: &mut BackendMemoryContexts<'a>,
        active: bool,
        control: &ProductionControl<'a>,
    ) -> Result<SessionCaches<'a>, SQLError> {
        let top = BackendMemoryContexts::ROOT;
        let parameters = tree.child(
            top,
            MemoryContextKind::Parameters,
            None,
            ContextAllocations::default(),
        )?;
        let settings = tree.child(
            parameters,
            MemoryContextKind::ParameterIndex,
            None,
            ContextAllocations::measure(&*self.parameters.lock(), control)?,
        )?;
        // Savepoint creation already holds the frame lock when it snapshots the session settings.
        let frames = self.transactions.lock();
        let state = self.state.read();
        let mut owners: ProductionVec<'_, (MemoryContextId, &dyn ObserveAllocations)> =
            ProductionVec::new(*control);
        owners.extend_from_slice(&[
            (top, &state.authorization),
            (top, &state.listened_channels),
            (top, &state.sequence_currvals),
            (top, &state.last_sequence),
            (parameters, &state.search_path),
            (parameters, &state.parameter_scopes),
            (settings, &state.session_vars),
        ])?;
        if let Some(graph) = &state.graph_overlay {
            owners.push_copy((top, &graph.names))?;
        }
        let mut saved = ProductionVec::new(*control);
        if active || !frames.is_empty() {
            let mut parent = tree.child(
                top,
                MemoryContextKind::Transaction,
                None,
                ContextAllocations::buffer(&frames),
            )?;
            for (index, frame) in frames.iter().enumerate() {
                if index != 0 {
                    parent = tree.child(
                        parent,
                        MemoryContextKind::Subtransaction,
                        None,
                        ContextAllocations::default(),
                    )?;
                }
                owners.push_copy((parent, frame))?;
                saved.push_produced(control.finish(
                    (parent, frame.session_snapshot.statement_cache.clone()),
                    control.empty_reservation(),
                )?)?;
                for savepoint in &frame.savepoints {
                    parent = tree.child(
                        parent,
                        MemoryContextKind::Subtransaction,
                        None,
                        ContextAllocations::default(),
                    )?;
                    owners.push_copy((parent, savepoint))?;
                    saved.push_produced(control.finish(
                        (parent, savepoint.session_snapshot.statement_cache.clone()),
                        control.empty_reservation(),
                    )?)?;
                }
            }
        }
        AllocationUsage::measure_each(owners.iter().copied(), control, |id, extents| {
            tree.include(id, extents.into())
        })?;
        Ok(SessionCaches {
            current: state.sql_statement_cache.checkpoint(),
            saved,
        })
    }
}

/// The buffer owns inline records. Payloads that belong to distinct child contexts, database snapshots or lock-manager registrations are observed by their respective owners.
fn records<T>(
    observer: &mut AllocationObserver<'_, '_>,
    values: &Vec<T>,
) -> Result<(), ValueRetentionError> {
    observer.buffer::<T>(values.len(), values.capacity())
}

impl ObserveAllocations for TransactionFrame {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        records(observer, &self.xid_levels)?;
        records(observer, &self.savepoints)?;
        records(observer, &self.row_changes)?;
        observer.child(&self.prepared_changes)?;
        observer.child(&self.fixed_catalog_baseline)?;
        observer.child(&self.session_snapshot)?;
        observer.child(&self.statistics_changes)?;
        observer.child(&self.relation_writes)?;
        observer.child(&self.statistics_settlement)?;
        observer.child(&self.deferred_foreign_key_checks)?;
        observer.child(&self.deferred_constraint_trigger_events)?;
        observer.child(&self.pending_listen_actions)?;
        observer.child(&self.pending_notifications)?;
        observer.child(&self.constraint_modes.named)
    }
}

impl ObserveAllocations for TransactionSavepoint {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.name)?;
        observer.child(&self.session_snapshot)?;
        observer.child(&self.statistics_changes)?;
        observer.child(&self.relation_writes)?;
        observer.child(&self.deferred_foreign_key_checks)?;
        observer.child(&self.deferred_constraint_trigger_events)?;
        observer.child(&self.pending_listen_actions)?;
        observer.child(&self.pending_notifications)?;
        observer.child(&self.constraint_modes.named)
    }
}

impl ObserveAllocations for SessionStateSnapshot {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.portal_names)?;
        observer.child(&self.values.authorization)?;
        observer.child(&self.values.listened_channels)?;
        observer.child(&self.values.search_path)?;
        observer.child(&self.values.parameter_scopes)?;
        observer.child(&self.values.session_vars)?;
        observer.child(&self.values.sequence_currvals)?;
        observer.child(&self.values.last_sequence)?;
        if let Some(graph) = &self.values.graph_overlay {
            observer.child(&graph.names)?;
        }
        observer.child(&self.command_overlays)
    }
}

impl ObserveAllocations for crate::PendingListenAction {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            Self::Listen(channel) | Self::Unlisten(channel) => observer.child(channel),
            Self::UnlistenAll => Ok(()),
        }
    }
}
