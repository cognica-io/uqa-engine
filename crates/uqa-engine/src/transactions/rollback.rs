//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select catalog recovery while the backend still owns the changes being undone.

use super::{
    Engine, EngineDataSnapshot, FrameDataSnapshot, SessionStateSnapshot, TransactionDirtyState,
    TransactionFrame,
};
use uqa_storage::key_value::KeyValueReadRevision;

/// The definition cache and the observed record view identify the state
/// from which the transaction or savepoint selected its undo snapshot.
#[derive(Clone)]
pub(crate) struct RollbackCatalog {
    definitions: crate::capabilities::DefinitionRevision,
    records: KeyValueReadRevision,
}

impl RollbackCatalog {
    pub(super) fn capture(engine: &Engine) -> Option<Self> {
        let records = engine.epochs.seen_storage_read_view.lock().clone()?;
        if records.has_private_changes() {
            return None;
        }
        Some(Self {
            definitions: engine.catalog_definition_revision(),
            records,
        })
    }
}

pub(super) enum RollbackWork {
    /// Local state or the durable view changed, or its identity is unavailable.
    Restore,
    /// Only session state and temporary values can require undo.
    RetainCatalog,
}

impl Engine {
    /// Until the first private mutation, a command can adopt a newer committed
    /// view. Undo then starts from that view. Never move the original of a
    /// captured transaction or savepoint or revive plans from the older view.
    pub(super) fn refresh_frame_catalog(
        &self,
        frame: &mut TransactionFrame,
    ) -> uqa_storage::StorageBackendResult<()> {
        self.refresh_pinned_transaction_snapshot()?;
        let (FrameDataSnapshot::Deferred(_), Some(original)) =
            (&frame.data_snapshot, &mut frame.session_snapshot.catalog)
        else {
            return Ok(());
        };
        let seen = self.epochs.seen_storage_read_view.lock().clone();
        if let Some(current) = seen.filter(|view| {
            view != &original.records && view.same_private_changes(&original.records)
        }) {
            frame.session_snapshot.statement_cache =
                crate::statement_cache::StatementCacheCheckpoint::default();
            original.definitions = self.catalog_definition_revision();
            original.records = current;
        }
        Ok(())
    }

    pub(super) fn rollback_work(&self, session: &SessionStateSnapshot) -> RollbackWork {
        let (Some(backend), Some(captured)) = (&self.storage.backend, &session.catalog) else {
            return RollbackWork::Restore;
        };
        let dirty = self.transaction_dirty_state();
        // After rollback an empty overlay cannot distinguish an unwritten
        // transaction from one whose changes just disappeared. Decide here.
        // An inactive backend can also report no writes. Only a live
        // transaction can attest to the changes at this boundary.
        if !dirty.table_data
            && !dirty.table_catalog
            && !dirty.catalog_registry
            && captured.definitions == self.catalog_definition_revision()
            && self.epochs.seen_storage_read_view.lock().as_ref() == Some(&captured.records)
            && backend.in_transaction()
            && matches!(backend.transaction_has_written(), Ok(false))
        {
            RollbackWork::RetainCatalog
        } else {
            RollbackWork::Restore
        }
    }

    pub(super) fn restore_persistent_catalog(&self, errors: &mut Vec<String>) {
        if let Err(error) = self.drop_persistent_value_indexes() {
            errors.push(format!("value-index retirement: {error}"));
        }
        self.reload_catalogs_after_rollback(errors);
    }
}

impl RollbackWork {
    pub(super) fn apply(
        self,
        engine: &Engine,
        snapshot: Option<&EngineDataSnapshot>,
        dirty: TransactionDirtyState,
        errors: &mut Vec<String>,
    ) {
        let retain = matches!(self, Self::RetainCatalog) && errors.is_empty();
        if let Some(snapshot) = snapshot {
            if let Err(error) = engine.restore_transaction_data(snapshot, retain) {
                errors.push(format!("memory restore: {error}"));
            }
        }
        engine.restore_transaction_dirty_state(dirty);
        if !retain || !errors.is_empty() {
            engine.restore_persistent_catalog(errors);
        }
    }
}
