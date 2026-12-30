//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction failure recovery and cleanup ownership.

use super::{
    ConstraintModeState, Engine, EngineDataSnapshot, SQLError, SessionStateSnapshot,
    StorageBackendError, StorageBackendResult, StorageSavepointId, TransactionCharacteristicsState,
    TransactionDirtyState, TransactionFrame, TransactionStatus,
};

#[cfg(test)]
mod tests;

pub(super) fn panic_description(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>")
}

struct StatementAbortSnapshot {
    storage_savepoint: Option<StorageSavepointId>,
    session: SessionStateSnapshot,
    data: Option<std::sync::Arc<EngineDataSnapshot>>,
    dirty: TransactionDirtyState,
    keep_mark: Option<u32>,
    /// The length the frame's row changes return to.
    row_changes: usize,
    statistics_changes: crate::statistics::StatisticsChanges,
    deferred_constraint_checks: Vec<crate::DeferredConstraintCheck>,
    deferred_constraint_trigger_events:
        Vec<uqa_execution::mutation::triggers::DeferredConstraintTriggerEvent>,
    pending_listen_actions: Vec<crate::PendingListenAction>,
    pending_notifications: Vec<crate::PendingNotification>,
    constraint_modes: ConstraintModeState,
    characteristics: TransactionCharacteristicsState,
    first_snapshot_set: bool,
}

impl StatementAbortSnapshot {
    fn restore_frame(self, frame: &mut TransactionFrame, backend_aborted: bool) {
        if frame.savepoints.is_empty() {
            frame.xid_levels.clear();
            frame.virtual_transaction = None;
        } else if let Some(current) = frame.xid_levels.last_mut() {
            *current = None;
        }
        frame.status = if backend_aborted {
            TransactionStatus::FailedBackendAborted
        } else {
            TransactionStatus::Failed
        };
        frame.row_changes.truncate(self.row_changes);
        frame.statistics_changes = self.statistics_changes;
        frame.deferred_constraint_checks = self.deferred_constraint_checks;
        frame.deferred_constraint_trigger_events = self.deferred_constraint_trigger_events;
        frame.pending_listen_actions = self.pending_listen_actions;
        frame.pending_notifications = self.pending_notifications;
        frame.constraint_modes = self.constraint_modes;
        frame.characteristics = self.characteristics;
        frame.first_snapshot_set = self.first_snapshot_set;
    }
}

fn statement_abort_snapshot(frame: &TransactionFrame) -> StatementAbortSnapshot {
    if let Some(savepoint) = frame.savepoints.last() {
        return StatementAbortSnapshot {
            storage_savepoint: Some(savepoint.storage_savepoint),
            session: savepoint.session_snapshot.clone(),
            data: savepoint.data_snapshot.clone(),
            dirty: savepoint.dirty,
            keep_mark: Some(savepoint.lock_mark),
            row_changes: savepoint.row_changes,
            statistics_changes: savepoint.statistics_changes.clone(),
            deferred_constraint_checks: savepoint.deferred_constraint_checks.clone(),
            deferred_constraint_trigger_events: savepoint
                .deferred_constraint_trigger_events
                .clone(),
            pending_listen_actions: savepoint.pending_listen_actions.clone(),
            pending_notifications: savepoint.pending_notifications.clone(),
            constraint_modes: savepoint.constraint_modes.clone(),
            characteristics: savepoint.characteristics,
            // PostgreSQL's FirstSnapshotSet belongs to the top transaction, not to a subtransaction or savepoint. Once any statement has acquired a snapshot, error recovery must never make it false.
            first_snapshot_set: frame.first_snapshot_set,
        };
    }
    StatementAbortSnapshot {
        storage_savepoint: None,
        session: frame.session_snapshot.clone(),
        data: frame.data_snapshot.as_ref().cloned(),
        dirty: frame.dirty_at_begin,
        keep_mark: frame
            .storage_savepoint
            .as_ref()
            .map(|_| frame.begin_lock_mark.saturating_sub(1)),
        row_changes: 0,
        statistics_changes: crate::statistics::StatisticsChanges::new(),
        deferred_constraint_checks: Vec::new(),
        deferred_constraint_trigger_events: Vec::new(),
        pending_listen_actions: Vec::new(),
        pending_notifications: Vec::new(),
        constraint_modes: ConstraintModeState::default(),
        characteristics: frame.characteristics,
        first_snapshot_set: frame.first_snapshot_set,
    }
}

impl Engine {
    /// Retain uncertain completion when adding cleanup context, including while the caller holds the transaction stack.
    pub(super) fn rollback_cleanup_error(rollback: &SQLError, detail: String) -> SQLError {
        if rollback.sqlstate() == Some("08007") {
            SQLError::Routine {
                sqlstate: "08007".into(),
                message: detail,
            }
        } else {
            SQLError::Internal(detail)
        }
    }

    pub(crate) fn abort_sql_transaction_after_error(&self, error: SQLError) -> SQLError {
        let cleanup_errors = self.abort_transaction_after_failure();
        if cleanup_errors.is_empty() {
            error
        } else {
            super::error::attach(
                error,
                self.transaction_abort_cleanup_error(cleanup_errors.join("; ")),
                "transaction abort cleanup failed",
                std::convert::identity,
            )
        }
    }

    /// Own admission and completion of an operation in the current transaction. No callback runs in a failed or unresolved frame, and admitted failures restore the original transaction or savepoint before returning.
    pub(crate) fn run_existing_transaction_operation<R, E: super::TransactionError>(
        &self,
        operation: impl FnOnce() -> Result<R, E>,
        map_cleanup_error: impl Fn(SQLError) -> E,
    ) -> Result<R, E> {
        let _statement = self.lock_statement_gate();
        let status = self
            .session
            .transactions
            .lock()
            .last()
            .map(|frame| frame.status)
            .ok_or_else(|| {
                map_cleanup_error(SQLError::Internal(
                    "transaction operation has no active frame".into(),
                ))
            })?;
        if let Some(error) = Self::transaction_status_error(status) {
            return Err(map_cleanup_error(error));
        }
        self.finish_transaction_operation(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)),
            map_cleanup_error,
        )
    }

    pub(super) fn finish_transaction_operation<R, E: super::TransactionError>(
        &self,
        result: std::thread::Result<Result<R, E>>,
        map_cleanup_error: impl Fn(SQLError) -> E,
    ) -> Result<R, E> {
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                let cleanup_errors = self.abort_transaction_after_failure();
                if cleanup_errors.is_empty() {
                    Err(error)
                } else {
                    Err(super::error::attach(
                        error,
                        self.transaction_abort_cleanup_error(cleanup_errors.join("; ")),
                        "transaction abort cleanup failed",
                        map_cleanup_error,
                    ))
                }
            }
            Err(payload) => {
                let cleanup_errors = self.abort_transaction_after_failure();
                if cleanup_errors.is_empty() {
                    std::panic::resume_unwind(payload)
                }
                Err(map_cleanup_error(self.transaction_abort_cleanup_error(
                    format!(
                        "transaction abort after panic failed: {}; original panic: {}",
                        cleanup_errors.join("; "),
                        panic_description(payload.as_ref())
                    ),
                )))
            }
        }
    }

    fn transaction_abort_cleanup_error(&self, detail: String) -> SQLError {
        if let Some(transaction) = self.pending_transaction_completion() {
            Self::pending_completion_error(transaction, detail)
        } else {
            SQLError::Internal(detail)
        }
    }

    fn abort_transaction_after_failure(&self) -> Vec<String> {
        let _statement = self.lock_statement_gate();
        let mut cleanup_errors = Vec::new();
        let mut stack = self.session.transactions.lock();
        let Some(frame) = stack.last() else {
            return cleanup_errors;
        };
        if frame.status != TransactionStatus::Active {
            return cleanup_errors;
        }

        let rollback_state = statement_abort_snapshot(frame);
        let storage_savepoint = rollback_state.storage_savepoint.or(frame.storage_savepoint);
        let outer_frame = &stack[0];
        let nontransactional_sequence_values = outer_frame
            .nontransactional_sequence_values
            .read()
            .values()
            .clone();
        let backend_aborted = match self
            .rollback_failed_statement_backend(&stack, storage_savepoint)
        {
            Ok(aborted) => aborted,
            Err(rollback_error) => {
                cleanup_errors.push(format!("storage rollback: {rollback_error}"));
                let pending =
                    Self::retain_pending_completion(&mut stack, &rollback_error, true).is_some();
                if pending
                    || storage_savepoint.is_some()
                    || self
                        .storage
                        .backend
                        .as_ref()
                        .is_some_and(|backend| backend.in_transaction())
                {
                    if !pending {
                        stack.last_mut().expect("retained frame").status =
                            TransactionStatus::Failed;
                    }
                    return cleanup_errors;
                }
                true
            }
        };

        self.restore_graph_transaction_overlay(&rollback_state.session);
        if let Some(snapshot) = rollback_state.data.as_ref() {
            if let Err(restore_error) = self.restore_transaction_data(snapshot) {
                cleanup_errors.push(format!("memory restore: {restore_error}"));
            }
        }
        self.restore_transaction_dirty_state(rollback_state.dirty);
        if let Err(error) = self.drop_persistent_value_indexes() {
            cleanup_errors.push(format!("value-index retirement: {error}"));
        }
        if self.storage.backend.is_some() {
            self.reload_catalogs_after_rollback(&mut cleanup_errors);
        }
        self.restore_session_after_rollback(
            &rollback_state.session,
            &nontransactional_sequence_values,
            &crate::statistics::AnalyzedHeaps::retained(&stack),
            backend_aborted,
            &mut cleanup_errors,
        );
        if let Some(frame) = stack.last_mut() {
            self.abort_origin_levels(frame, frame.savepoints.len(), &mut cleanup_errors);
            if let Some(savepoint) = frame.savepoints.last().filter(|_| !backend_aborted) {
                frame
                    .prepared_changes
                    .rollback_to(savepoint.prepared_change_mark)
                    .undo_with_routines(
                        self.session.prepared.write().values_mut(),
                        &self.session.routine_bodies,
                    );
            } else {
                frame.prepared_changes.undo_with_routines(
                    self.session.prepared.write().values_mut(),
                    &self.session.routine_bodies,
                );
            }
        }
        self.release_aborted_statement_locks(rollback_state.keep_mark);
        // The index of changed rows is built again from the row changes when a read needs it.
        if let Some(outer) = stack.first_mut() {
            outer.fixed_identities = None;
        }
        if let Some(frame) = stack.last_mut() {
            std::mem::take(frame.active_relation_writes())
                .abort(&self.session.cumulative, &self.statistics.cumulative);
            rollback_state.restore_frame(frame, backend_aborted);
        }
        cleanup_errors
    }

    fn rollback_failed_statement_backend(
        &self,
        stack: &[TransactionFrame],
        storage_savepoint: Option<StorageSavepointId>,
    ) -> StorageBackendResult<bool> {
        let Some(backend) = self.storage.backend.as_ref() else {
            return Ok(false);
        };
        // Nested frames retain the outer writes and locks. Deferred savepoints have no backend state until writer promotion.
        if let Some(savepoint) = storage_savepoint {
            if !Self::backend_savepoints_deferred(stack) {
                backend.rollback_to_savepoint(savepoint)?;
            }
            return Ok(false);
        }
        backend.rollback_transaction()?;
        if backend.in_transaction() {
            return Err(StorageBackendError::Other(
                "storage rollback did not end the transaction; transaction state is retained"
                    .into(),
            ));
        }
        Ok(true)
    }

    fn release_aborted_statement_locks(&self, keep_mark: Option<u32>) {
        if let Some(mark) = keep_mark {
            self.row_locks.release_mark_above(self.session_id, mark);
        } else {
            self.row_locks.release_transaction(self.session_id);
        }
    }
}

pub(super) fn failed_transaction_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "25P02".into(),
        message: "current transaction is aborted, commands ignored until end of transaction block"
            .into(),
    }
}
