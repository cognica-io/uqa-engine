//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Coordination of transaction frames and their storage snapshots.
//!
//! Memory snapshot acquisition is ordered by the statement gate, the table registry and its per-table state, the durable registries (`graphs`, `models`, `scoring_params`, `views`, `catalog_indexes`, `database_security`, `schemas`, `path_indexes`, `sequences`, `sequence_object_ids`, `sequence_persistence`, `sequence_security`, `named_analyzers`, `table_field_analyzers`, `foreign_wrappers`, `foreign_servers`, `foreign_tables`, `foreign_table_security`, `sql_user_functions`, `roles`, `role_memberships`, `triggers`, and `rules`), and finally in-memory FDW rows. Durable restore uses the same registry order. Callers must enter through this coordinator instead of holding an individual registry lock across snapshot or restore.

use super::{
    failed_transaction_error, BackendTransactionMode, ConstraintModeState, Engine,
    FrameDataSnapshot, SQLError, SessionStateSnapshot, StorageBackendError, StorageSavepointId,
    TransactionCharacteristicsState, TransactionDirtyState, TransactionFrame, TransactionFrameKind,
    TransactionIntent, TransactionStatus,
};

impl TransactionFrame {
    pub(super) fn active_xid(&self) -> Option<u32> {
        self.xid_levels.last()?.as_ref()?.assigned_xid()
    }
}

impl crate::state::SessionContext {
    /// Record a catalog tuple write under the outer transaction, which also owns deferred publication.
    pub(crate) fn record_catalog_tuple_write(&self) -> bool {
        self.record_catalog_write(None)
    }

    /// The outer frame publishes tuple changes. The active frame owns undo
    /// of executable dependencies until its next release or rollback.
    pub(crate) fn record_catalog_write(
        &self,
        registry: Option<uqa_execution::statement::prepared::invalidation::CatalogRegistryChange>,
    ) -> bool {
        let mut stack = self.transactions.lock();
        let Some(outer) = stack.first_mut() else {
            return false;
        };
        outer
            .tuple_commands
            .get_or_insert_default()
            .record_catalog_write();
        if let Some(change) = registry {
            stack
                .last_mut()
                .expect("transaction has an outer frame")
                .prepared_changes
                .record_registry(change);
        }
        true
    }
}

impl Engine {
    pub(super) fn transaction_dirty_state(&self) -> TransactionDirtyState {
        TransactionDirtyState {
            table_data: self
                .epochs
                .table_data
                .dirty
                .load(std::sync::atomic::Ordering::Acquire),
            table_catalog: self
                .epochs
                .table_catalog
                .dirty
                .load(std::sync::atomic::Ordering::Acquire),
            catalog_registry: self
                .epochs
                .catalog_registry
                .dirty
                .load(std::sync::atomic::Ordering::Acquire),
        }
    }

    pub(super) fn restore_transaction_dirty_state(&self, state: TransactionDirtyState) {
        self.epochs
            .table_data
            .dirty
            .store(state.table_data, std::sync::atomic::Ordering::Release);
        self.epochs
            .table_catalog
            .dirty
            .store(state.table_catalog, std::sync::atomic::Ordering::Release);
        self.epochs
            .catalog_registry
            .dirty
            .store(state.catalog_registry, std::sync::atomic::Ordering::Release);
    }

    pub fn begin(&self) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        let mut stack = self.session.transactions.lock();
        if let Some(error) = stack
            .last()
            .and_then(|frame| Self::transaction_status_error(frame.status))
        {
            return Err(error);
        }
        let characteristics = self.transaction_characteristics_for_begin(
            &stack,
            uqa_sql::ast::TransactionCharacteristics::default(),
        );
        self.begin_transaction_frame(
            &mut stack,
            characteristics.read_only,
            true,
            TransactionFrameKind::ExplicitBlock,
            characteristics,
        )
    }

    /// Commit the topmost transaction frame.
    pub fn commit(&self) -> Result<(), SQLError> {
        self.run_transaction_statement(uqa_sql::ast::TransactionStmt::Commit)
    }

    /// Roll back the topmost transaction frame.
    pub fn rollback(&self) -> Result<(), SQLError> {
        self.run_transaction_statement(uqa_sql::ast::TransactionStmt::Rollback)
    }

    /// Mark a savepoint inside the current transaction.
    pub fn savepoint(&self, name: &str) -> Result<(), SQLError> {
        self.run_transaction_statement(uqa_sql::ast::TransactionStmt::Savepoint(name.to_string()))
    }

    /// Release a savepoint.
    pub fn release_savepoint(&self, name: &str) -> Result<(), SQLError> {
        self.run_transaction_statement(uqa_sql::ast::TransactionStmt::ReleaseSavepoint(
            name.to_string(),
        ))
    }

    /// Roll back to a named savepoint.
    pub fn rollback_to_savepoint(&self, name: &str) -> Result<(), SQLError> {
        self.run_transaction_statement(uqa_sql::ast::TransactionStmt::RollbackToSavepoint(
            name.to_string(),
        ))
    }

    /// Number of currently-open transaction frames (`BEGIN` count
    /// minus `COMMIT/ROLLBACK` count). Useful for assertions in tests
    /// and for status displays in the CLI.
    pub fn transaction_depth(&self) -> usize {
        self.session_execution_view().transaction_depth()
    }

    /// Whether the current transaction has failed and requires rollback.
    /// This reports the engine's transaction state, including failures raised
    /// outside SQL text execution and recovery through a savepoint.
    pub fn transaction_failed(&self) -> bool {
        self.session
            .transactions
            .lock()
            .last()
            .is_some_and(|frame| frame.status.failed())
    }

    /// Physical write identity of an unresolved completion. Read-only serializable completion has no physical receipt; use `pending_transaction_completion` to inspect either kind. Callers must not replay transaction bodies.
    pub fn pending_commit(&self) -> Option<uqa_storage::mvcc::StorageTransactionId> {
        match self.pending_transaction_completion()? {
            uqa_storage::mvcc::TransactionOutcomeId::Records(transaction) => Some(transaction),
            uqa_storage::mvcc::TransactionOutcomeId::Serializable(_) => None,
        }
    }

    /// Retained physical or logical completion identity. Only completion resolution or whole-transaction rollback may proceed while this is present. A failed transaction retains its rollback intent even when the caller requests COMMIT.
    pub fn pending_transaction_completion(
        &self,
    ) -> Option<uqa_storage::mvcc::TransactionOutcomeId> {
        self.session.transactions.lock().last().and_then(|frame| {
            if let TransactionStatus::CommitPending(transaction)
            | TransactionStatus::RollbackPending(transaction) = frame.status
            {
                Some(transaction)
            } else {
                None
            }
        })
    }

    pub(crate) fn in_transaction_block(&self) -> bool {
        self.session
            .transactions
            .lock()
            .last()
            .is_some_and(|frame| !frame.kind.is_implicit())
    }

    pub(crate) fn begin_implicit_statement_transaction(
        &self,
        read_only: bool,
    ) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        let mut stack = self.session.transactions.lock();
        if !stack.is_empty() {
            return Err(SQLError::Internal(
                "implicit statement transaction started inside an explicit transaction".into(),
            ));
        }
        let characteristics = self.default_transaction_characteristics();
        self.begin_transaction_frame(
            &mut stack,
            read_only,
            true,
            if read_only {
                TransactionFrameKind::ImplicitRead
            } else {
                TransactionFrameKind::ImplicitStatement
            },
            characteristics,
        )
    }

    /// Start the implicit transaction segment owned by a multi-statement simple-query message.
    pub fn begin_simple_query_transaction(&self) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        let mut stack = self.session.transactions.lock();
        if !stack.is_empty() {
            return Err(SQLError::Internal(
                "implicit transaction block started inside another transaction".into(),
            ));
        }
        let characteristics = self.default_transaction_characteristics();
        self.begin_transaction_frame(
            &mut stack,
            characteristics.read_only,
            true,
            TransactionFrameKind::SimpleQuery,
            characteristics,
        )
    }

    /// One extended-protocol operation. Messages before Sync share a transaction.
    /// Parse, Describe and Bind retain their own failed-frame admission rules.
    /// Errors during conversion and delivery abort the same frame as SQL errors.
    pub fn extended_query_message<T>(
        &self,
        operation: impl FnOnce() -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let _statement = self.lock_statement_gate();
        if self.transaction_depth() == 0 {
            self.begin_simple_query_transaction()?;
        }
        self.finish_transaction_operation(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)),
            std::convert::identity,
        )
    }

    /// Complete only a segment that was never promoted to an explicit block.
    pub fn sync_extended_query(&self) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        let implicit = self
            .session
            .transactions
            .lock()
            .last()
            .is_some_and(|frame| frame.kind == TransactionFrameKind::SimpleQuery);
        if implicit {
            if self.transaction_failed() {
                self.rollback()
            } else {
                self.commit()
            }
        } else {
            Ok(())
        }
    }

    /// Promote the current simple-query transaction to an explicit block after `BEGIN`.
    pub fn promote_simple_query_transaction(&self) -> Result<(), SQLError> {
        let mut stack = self.session.transactions.lock();
        let frame = stack.last_mut().ok_or_else(|| {
            SQLError::Internal("promote implicit transaction without an open frame".into())
        })?;
        frame.kind = TransactionFrameKind::ExplicitBlock;
        Ok(())
    }

    pub(super) fn begin_transaction_frame(
        &self,
        stack: &mut Vec<TransactionFrame>,
        read_only: bool,
        defer_write_lock: bool,
        kind: TransactionFrameKind,
        mut characteristics: TransactionCharacteristicsState,
    ) -> Result<(), SQLError> {
        // A PostgreSQL subtransaction cannot relax the enclosing transaction's read-only mode. This is also the invariant relied on by PL/pgSQL EXCEPTION blocks, which use nested engine frames as subtransactions.
        if stack
            .last()
            .is_some_and(|frame| frame.characteristics.read_only)
        {
            characteristics.read_only = true;
        }
        let read_only = read_only || characteristics.read_only;
        let outer = stack.is_empty();
        let virtual_transaction = outer
            .then(|| self.row_locks.begin_virtual_transaction(self.session_id))
            .transpose()?;
        let started_at_micros = self.statement_timestamp_micros();
        let (storage_savepoint, data_snapshot, snapshot_baseline) = if outer {
            let (data_snapshot, baseline) =
                self.begin_outer_transaction_with_notifications(read_only, defer_write_lock, kind)?;
            (None, data_snapshot, baseline)
        } else {
            stack[0].select_original_data(self)?;
            let baseline = stack[0].snapshot_baseline.clone();
            let savepoint = StorageSavepointId::allocate();
            let snapshot = FrameDataSnapshot::nested(self, stack, savepoint)?;
            (Some(savepoint), snapshot, baseline)
        };
        // Successful admission selects the rollback state from the same refreshed catalog as the data snapshot. The preceding state belongs only to failed-BEGIN recovery; retaining it would keep invalidated analysis alive and resurrect its cache on rollback.
        let session_snapshot = self.snapshot_session_state();
        let (constraint_modes, deferred_foreign_key_checks, deferred_constraint_trigger_events) =
            stack.last().map_or_else(
                || (ConstraintModeState::default(), Vec::new(), Vec::new()),
                |frame| {
                    (
                        frame.constraint_modes.clone(),
                        frame.deferred_foreign_key_checks.clone(),
                        frame.deferred_constraint_trigger_events.clone(),
                    )
                },
            );
        let (lock_mark, next_lock_mark) = stack.last_mut().map_or((0, 1), |frame| {
            let lock_mark = frame.next_lock_mark;
            frame.next_lock_mark = frame.next_lock_mark.saturating_add(1);
            (lock_mark, frame.next_lock_mark)
        });
        let backend_mode = self.frame_backend_mode(outer, defer_write_lock);
        let nontransactional_sequence_values =
            Self::transaction_sequence_values(data_snapshot.as_ref().map(std::sync::Arc::as_ref));
        stack.push(TransactionFrame {
            started_at_micros,
            kind,
            storage_savepoint,
            intent: if read_only {
                TransactionIntent::ReadOnly
            } else {
                TransactionIntent::ReadWrite
            },
            backend_mode,
            status: TransactionStatus::Active,
            characteristics,
            first_snapshot_set: false,
            temporary_access: false,
            fixed_snapshot: None,
            fixed_catalog_records: None,
            fixed_catalog_baseline: None,
            xid_levels: vec![None],
            tuple_commands: None,
            virtual_transaction,
            savepoints: Vec::new(),
            session_snapshot,
            data_snapshot,
            dirty_at_begin: self.transaction_dirty_state(),
            prepared_changes: uqa_execution::statement::prepared::invalidation::PreparedInvalidationLog::default(),
            begin_lock_mark: lock_mark,
            lock_mark,
            next_lock_mark,
            snapshot_baseline: snapshot_baseline.clone(),
            row_changes: Vec::new(),
            fixed_identities: None,
            statistics_changes: crate::statistics::StatisticsChanges::new(),
            relation_writes: uqa_execution::cumulative::relations::RelationWrites::default(),
            statistics_settlement: crate::statistics::StatisticsSettlement::default(),
            deferred_foreign_key_checks,
            deferred_constraint_trigger_events,
            pending_listen_actions: Vec::new(),
            pending_notifications: Vec::new(),
            pending_notification_commit: parking_lot::Mutex::new(None),
            constraint_modes,
            nontransactional_sequence_values,
        });
        if let Some(savepoint) = storage_savepoint {
            super::fixed_identities::save_identities(stack, savepoint);
        }
        self.update_statement_row_lock_baseline(snapshot_baseline.row_changes);
        Ok(())
    }

    /// The backend transaction mode of a new frame: every frame of a versioned backend is versioned, and an outer frame that defers its write lock on a backend begins without it.
    fn frame_backend_mode(&self, outer: bool, defer_write_lock: bool) -> BackendTransactionMode {
        if self.versioned_backend_transactions() {
            BackendTransactionMode::Versioned
        } else if outer && defer_write_lock && self.storage.backend.is_some() {
            BackendTransactionMode::Deferred
        } else {
            BackendTransactionMode::Writer
        }
    }

    fn begin_outer_transaction_with_notifications(
        &self,
        read_only: bool,
        defer_write_lock: bool,
        kind: TransactionFrameKind,
    ) -> Result<
        (
            FrameDataSnapshot,
            crate::row_locks::TransactionSnapshotBaseline,
        ),
        SQLError,
    > {
        self.begin_notification_transaction()?;
        self.begin_outer_transaction_snapshot(read_only, defer_write_lock, kind)
            .map_err(|error| match self.rollback_notification_state() {
                Ok(()) => error,
                Err(notification_error) => SQLError::Internal(format!(
                    "{error}; asynchronous notification begin rollback failed: {notification_error}"
                )),
            })
    }

    /// Return the transaction ID that creates a new tuple version. IDs are allocated lazily, and a first write below a savepoint allocates every missing ancestor ID before the active subtransaction ID, matching `PostgreSQL`'s top-XID/sub-XID hierarchy. Direct in-memory APIs intentionally omit a heavyweight transaction snapshot when no frame is open; each such autocommit row write still receives its own durable XID.
    pub(crate) fn tuple_version_xid(&self) -> Result<u32, SQLError> {
        if let Some(xid) = self.assign_tuple_xid_in_frame()? {
            return Ok(xid);
        }
        self.row_locks.allocate_transaction_xid()
    }

    pub(crate) fn current_command_counter(
        &self,
    ) -> Option<std::sync::Arc<uqa_execution::query::scope::TransactionCommandCounter>> {
        self.session
            .transactions
            .lock()
            .first()
            .and_then(|outer| outer.tuple_commands.clone())
    }

    pub(crate) fn transaction_command_counter(
        &self,
    ) -> std::sync::Arc<uqa_execution::query::scope::TransactionCommandCounter> {
        self.session
            .transactions
            .lock()
            .first_mut()
            .map_or_else(std::sync::Arc::default, |outer| {
                std::sync::Arc::clone(outer.tuple_commands.get_or_insert_default())
            })
    }

    pub(crate) fn advance_command_visibility(&self) -> Result<(), SQLError> {
        let stack = self.session.transactions.lock();
        if let Some(counter) = stack
            .first()
            .and_then(|outer| outer.tuple_commands.as_ref())
        {
            counter.advance()?;
        }
        Ok(())
    }

    /// Successful row marks and writes share the XID of the active frame. Direct operations with no frame have no transaction-level lock to retain.
    pub(crate) fn assign_tuple_xid_in_frame(&self) -> Result<Option<u32>, SQLError> {
        self.assign_transaction_xid(&mut self.session.transactions.lock())
    }

    pub(super) fn assign_transaction_xid(
        &self,
        stack: &mut [TransactionFrame],
    ) -> Result<Option<u32>, SQLError> {
        let Some(frame) = stack.last() else {
            return Ok(None);
        };
        if let Some(xid) = frame.active_xid() {
            return Ok(Some(xid));
        }
        let mut parent = None;
        for frame in stack.iter_mut() {
            for xid in &mut frame.xid_levels {
                if xid.is_none() {
                    *xid = Some(
                        self.row_locks
                            .assign_transaction_id_with_parent(self.session_id, parent)?,
                    );
                }
                parent = xid
                    .as_ref()
                    .and_then(crate::row_locks::TransactionLock::assigned_xid);
            }
        }
        let xid =
            parent.ok_or_else(|| SQLError::Internal("transaction XID path is empty".into()))?;
        Ok(Some(xid))
    }

    fn begin_outer_transaction_snapshot(
        &self,
        read_only: bool,
        defer_write_lock: bool,
        kind: TransactionFrameKind,
    ) -> Result<
        (
            FrameDataSnapshot,
            crate::row_locks::TransactionSnapshotBaseline,
        ),
        SQLError,
    > {
        let Some(backend) = self.storage.backend.as_ref() else {
            let snapshot_gate = self
                .row_locks
                .begin_change_snapshot(&self.runtime.cancellation)?;
            self.synchronize_table_catalog()
                .map_err(|err| Self::storage_tx_error("BEGIN table catalog refresh", &err))?;
            self.synchronize_table_data()
                .map_err(|err| Self::storage_tx_error("BEGIN table data refresh", &err))?;
            self.synchronize_catalog_registries()
                .map_err(|err| Self::storage_tx_error("BEGIN registry refresh", &err))?;
            return Ok((
                FrameDataSnapshot::outer(self, kind)?,
                snapshot_gate.transaction_baseline(matches!(
                    kind,
                    TransactionFrameKind::ImplicitRead | TransactionFrameKind::ImplicitStatement
                ))?,
            ));
        };
        let snapshot_gate = if backend.transaction_model().is_versioned() {
            let gate = self
                .row_locks
                .begin_change_snapshot(&self.runtime.cancellation)?;
            backend
                .begin_upgradeable_transaction()
                .map_err(|err| Self::storage_tx_error("BEGIN logical transaction", &err))?;
            gate
        } else if read_only || defer_write_lock {
            let gate = self
                .row_locks
                .begin_change_snapshot(&self.runtime.cancellation)?;
            backend
                .begin_read_transaction()
                .map_err(|err| Self::storage_tx_error("BEGIN DEFERRED", &err))?;
            gate
        } else {
            // Take the writer registration before the snapshot gate so a writer already committing cannot deadlock with this snapshot.
            self.acquire_backend_writer_lock(0)?;
            let gate = match self
                .row_locks
                .begin_change_snapshot(&self.runtime.cancellation)
            {
                Ok(gate) => gate,
                Err(error) => {
                    self.row_locks.release_transaction(self.session_id);
                    return Err(error);
                }
            };
            if let Err(err) = backend.begin_transaction() {
                self.row_locks.release_transaction(self.session_id);
                return Err(Self::storage_tx_error("BEGIN", &err));
            }
            gate
        };
        let mut before_refresh = None;
        let snapshot = self
            .refresh_pinned_transaction_snapshot_with(|| {
                before_refresh = Some(self.snapshot_session_state());
            })
            .map_err(|error| Self::storage_tx_error("BEGIN pinned snapshot refresh", &error))
            .and_then(|()| {
                snapshot_gate.transaction_baseline(matches!(
                    kind,
                    TransactionFrameKind::ImplicitRead | TransactionFrameKind::ImplicitStatement
                ))
            })
            .and_then(|baseline| {
                FrameDataSnapshot::outer(self, kind).map(|snapshot| (snapshot, baseline))
            });
        snapshot.map_err(|error| {
            let original = before_refresh.unwrap_or_else(|| self.snapshot_session_state());
            let recovered = self.recover_failed_begin_refresh(backend.as_ref(), &original, error);
            self.row_locks.release_transaction(self.session_id);
            recovered
        })
    }

    /// Register the physical backend writer this session holds in the logical lock manager. Eager writer frames (typed `begin`, direct transactions) and promoted deferred frames must both hold the structural backend-writer lock, otherwise a writer blocked on a row lock is invisible to the deadlock detector and a promoting SQL session waits at the storage layer instead of reporting `40P01`.
    pub(super) fn acquire_backend_writer_lock(&self, mark: u32) -> Result<(), SQLError> {
        self.row_locks.acquire_relation(
            self.session_id,
            self.row_locks.backend_writer_key(),
            crate::row_locks::RelationLockMode::AccessExclusive,
            mark,
            &self.runtime.cancellation,
        )
    }

    fn recover_failed_begin_refresh(
        &self,
        backend: &dyn uqa_storage::PersistentStorageBackend,
        session_snapshot: &SessionStateSnapshot,
        refresh_error: SQLError,
    ) -> SQLError {
        let cleanup = if let Err(error) = backend.rollback_transaction() {
            Some(Self::storage_tx_error("BEGIN refresh rollback", &error))
        } else {
            self.restore_graph_transaction_overlay(session_snapshot);
            let mut cleanup_errors = Vec::new();
            if let Err(error) = self.drop_persistent_value_indexes() {
                cleanup_errors.push(format!("value-index retirement: {error}"));
            }
            self.reload_catalogs_after_rollback(&mut cleanup_errors);
            (!cleanup_errors.is_empty()).then(|| SQLError::Internal(cleanup_errors.join("; ")))
        };
        self.restore_session_state(session_snapshot);
        match cleanup {
            Some(cleanup) => super::error::attach(
                refresh_error,
                cleanup,
                "failed BEGIN refresh cleanup",
                std::convert::identity,
            ),
            None => refresh_error,
        }
    }
    pub(super) fn storage_tx_error(action: &str, err: &StorageBackendError) -> SQLError {
        uqa_execution::storage_errors::storage_error(action, err)
    }

    pub(super) fn transaction_status_error(status: TransactionStatus) -> Option<SQLError> {
        match status {
            TransactionStatus::Active => None,
            TransactionStatus::CommitPending(transaction)
            | TransactionStatus::RollbackPending(transaction) => {
                Some(Self::pending_completion_error(
                    transaction,
                    "resolve the retained transaction before executing another statement",
                ))
            }
            TransactionStatus::Failed | TransactionStatus::FailedBackendAborted => {
                Some(failed_transaction_error())
            }
        }
    }

    pub(super) fn pending_completion_error(
        transaction: uqa_storage::mvcc::TransactionOutcomeId,
        detail: impl std::fmt::Display,
    ) -> SQLError {
        SQLError::Routine {
            sqlstate: "08007".into(),
            message: format!(
                "transaction {transaction:?} requires completion resolution: {detail}"
            ),
        }
    }
}
