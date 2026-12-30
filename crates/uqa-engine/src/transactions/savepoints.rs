//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL savepoint state and backend savepoint coordination.

use super::{
    snapshots::SnapshotBoundary, BackendTransactionMode, Engine, SQLError, StorageSavepointId,
    TransactionFrame, TransactionSavepoint, TransactionStatus,
};

impl Engine {
    /// A deferred outer frame still runs a backend read transaction, which cannot carry backend savepoints. Savepoints are then recorded on the frame only; promotion to a writer recreates every recorded savepoint on the write transaction, so `PostgreSQL`'s fresh READ COMMITTED snapshot per statement survives `SAVEPOINT` and nested `BEGIN`.
    pub(super) fn backend_savepoints_deferred(stack: &[TransactionFrame]) -> bool {
        stack
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Deferred)
    }

    pub(super) fn save_transaction_savepoint(
        &self,
        stack: &mut [TransactionFrame],
        name: String,
    ) -> Result<(), SQLError> {
        if stack.is_empty() {
            return Err(SQLError::Routine {
                sqlstate: "25P01".into(),
                message: "SAVEPOINT can only be used in transaction blocks".into(),
            });
        }
        stack[0].select_original_data(self)?;
        let session_snapshot = self.snapshot_session_state();
        let data_snapshot = Some(self.snapshot_transaction_data(SnapshotBoundary::PrivateUndo)?);
        let deferred = Self::backend_savepoints_deferred(stack);
        let storage_savepoint = StorageSavepointId::allocate();
        let frame = stack.last_mut().ok_or_else(|| {
            SQLError::Internal("SAVEPOINT lost its checked transaction frame".into())
        })?;
        if let Some(backend) = self.storage.backend.as_ref().filter(|_| !deferred) {
            backend
                .savepoint(storage_savepoint)
                .map_err(|err| Self::storage_tx_error("SAVEPOINT", &err))?;
        }
        let keep_mark = frame.lock_mark;
        frame.lock_mark = frame.next_lock_mark;
        frame.next_lock_mark = frame.next_lock_mark.saturating_add(1);
        let row_changes = frame.row_changes.len();
        let deferred_constraint_checks = frame.deferred_constraint_checks.clone();
        let deferred_constraint_trigger_events = frame.deferred_constraint_trigger_events.clone();
        let pending_listen_actions = frame.pending_listen_actions.clone();
        let pending_notifications = frame.pending_notifications.clone();
        let constraint_modes = frame.constraint_modes.clone();
        let prepared_change_mark = frame.prepared_changes.mark();
        frame.savepoints.push(TransactionSavepoint {
            name,
            storage_savepoint,
            characteristics: frame.characteristics,
            session_snapshot,
            data_snapshot,
            dirty: self.transaction_dirty_state(),
            prepared_change_mark,
            lock_mark: keep_mark,
            row_changes,
            statistics_changes: frame.statistics_changes.clone(),
            relation_writes: uqa_execution::cumulative::relations::RelationWrites::default(),
            deferred_constraint_checks,
            deferred_constraint_trigger_events,
            pending_listen_actions,
            pending_notifications,
            constraint_modes,
        });
        frame.xid_levels.push(None);
        super::fixed_identities::save_identities(stack, storage_savepoint);
        Ok(())
    }

    pub(super) fn release_transaction_savepoint(
        &self,
        stack: &mut [TransactionFrame],
        name: &str,
    ) -> Result<(), SQLError> {
        let deferred = Self::backend_savepoints_deferred(stack);
        let frame = stack.last_mut().ok_or_else(|| SQLError::Routine {
            sqlstate: "25P01".into(),
            message: "RELEASE SAVEPOINT can only be used in transaction blocks".into(),
        })?;
        let position = frame
            .savepoints
            .iter()
            .rposition(|savepoint| savepoint.name == name)
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "3B001".into(),
                message: format!("savepoint \"{name}\" does not exist"),
            })?;
        let storage_savepoint = frame.savepoints[position].storage_savepoint;
        let characteristics = frame.savepoints[position].characteristics;
        if let Some(backend) = self.storage.backend.as_ref().filter(|_| !deferred) {
            backend
                .release_savepoint(storage_savepoint)
                .map_err(|err| Self::storage_tx_error("RELEASE SAVEPOINT", &err))?;
        }
        frame.characteristics = characteristics;
        frame
            .prepared_changes
            .release(frame.savepoints[position].prepared_change_mark);
        frame.release_relation_writes(position);
        frame.savepoints.truncate(position);
        for xid in frame.xid_levels.drain(position + 1..).flatten() {
            xid.subcommit();
        }
        super::fixed_identities::follow_identities(stack, |identities| {
            identities.release(storage_savepoint)
        });
        Ok(())
    }

    pub(super) fn rollback_to_transaction_savepoint(
        &self,
        stack: &mut [TransactionFrame],
        name: &str,
    ) -> Result<(), SQLError> {
        let position = stack
            .last()
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "25P01".into(),
                message: "ROLLBACK TO SAVEPOINT can only be used in transaction blocks".into(),
            })?
            .savepoints
            .iter()
            .rposition(|savepoint| savepoint.name == name)
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "3B001".into(),
                message: format!("savepoint \"{name}\" does not exist"),
            })?;
        let deferred = Self::backend_savepoints_deferred(stack);
        let heaps = crate::statistics::AnalyzedHeaps::retained(stack);
        let frame = stack.last_mut().ok_or_else(|| SQLError::Routine {
            sqlstate: "25P01".into(),
            message: "ROLLBACK TO SAVEPOINT can only be used in transaction blocks".into(),
        })?;
        let nontransactional_sequence_values = frame
            .nontransactional_sequence_values
            .read()
            .values()
            .clone();
        let storage_savepoint = frame.savepoints[position].storage_savepoint;
        if let Some(backend) = self.storage.backend.as_ref().filter(|_| !deferred) {
            backend
                .rollback_to_savepoint(storage_savepoint)
                .map_err(|err| Self::storage_tx_error("ROLLBACK TO SAVEPOINT", &err))?;
        }
        let mut cleanup_errors = Vec::new();
        self.abort_origin_levels(frame, position + 1, &mut cleanup_errors);
        let savepoint = &frame.savepoints[position];
        self.restore_graph_transaction_overlay(&savepoint.session_snapshot);
        if let Some(snapshot) = savepoint.data_snapshot.as_ref() {
            if let Err(error) = self.restore_transaction_data(snapshot) {
                cleanup_errors.push(format!("memory restore: {error}"));
            }
        }
        self.restore_transaction_dirty_state(savepoint.dirty);
        if let Err(error) = self.drop_persistent_value_indexes() {
            cleanup_errors.push(format!("value-index retirement: {error}"));
        }
        if self.storage.backend.is_some() {
            self.reload_catalogs_after_rollback(&mut cleanup_errors);
        }
        self.restore_session_after_rollback(
            &savepoint.session_snapshot,
            &nontransactional_sequence_values,
            &heaps,
            false,
            &mut cleanup_errors,
        );
        frame
            .prepared_changes
            .rollback_to(savepoint.prepared_change_mark)
            .undo_with_routines(
                self.session.prepared.write().values_mut(),
                &self.session.routine_bodies,
            );
        let keep_mark = savepoint.lock_mark;
        frame.abort_savepoint_writes(
            position,
            &self.session.cumulative,
            &self.statistics.cumulative,
        );
        frame.restore_mutation_savepoint(position);
        frame.restore_pending_notification_savepoint(position);
        frame.savepoints.truncate(position + 1);
        frame.xid_levels.truncate(position + 2);
        let current_xid = frame.xid_levels.last_mut().ok_or_else(|| {
            SQLError::Internal("ROLLBACK TO SAVEPOINT lost its transaction XID level".into())
        })?;
        *current_xid = None;
        self.row_locks
            .release_mark_above(self.session_id, keep_mark);
        frame.lock_mark = frame.next_lock_mark;
        frame.next_lock_mark = frame.next_lock_mark.saturating_add(1);
        frame.status = TransactionStatus::Active;
        super::fixed_identities::follow_identities(stack, |identities| {
            identities.rollback_to(storage_savepoint)
        });
        if cleanup_errors.is_empty() {
            Ok(())
        } else {
            Err(SQLError::Internal(format!(
                "ROLLBACK TO SAVEPOINT completed but engine state restoration failed: {}",
                cleanup_errors.join("; ")
            )))
        }
    }
}

impl TransactionFrame {
    fn restore_mutation_savepoint(&mut self, position: usize) {
        let savepoint = &self.savepoints[position];
        self.row_changes.truncate(savepoint.row_changes);
        self.statistics_changes
            .clone_from(&savepoint.statistics_changes);
        self.deferred_constraint_checks
            .clone_from(&savepoint.deferred_constraint_checks);
        self.deferred_constraint_trigger_events
            .clone_from(&savepoint.deferred_constraint_trigger_events);
        self.constraint_modes
            .clone_from(&savepoint.constraint_modes);
        self.characteristics = savepoint.characteristics;
    }
}
