//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Deferred backend transactions, statement snapshots, and writer promotion.

use std::collections::BTreeMap;

use super::{
    BackendTransactionMode, Engine, FixedTransactionSnapshot, SQLError, TransactionFrame,
    TransactionIntent,
};

impl Engine {
    /// Idle requests observe committed catalogs before cache lookup. Active requests keep their current view until the statement scheduler admits them; transaction-exit commands need no catalog refresh.
    pub(crate) fn refresh_idle_statement_view(&self) -> Result<(), SQLError> {
        if self.query_table_snapshots.is_none() && self.transaction_depth() == 0 {
            self.refresh_statement_catalogs()?;
        }
        Ok(())
    }

    fn refresh_statement_catalogs(&self) -> Result<(), SQLError> {
        self.synchronize_table_catalog()
            .map_err(|error| Self::storage_tx_error("refresh table catalog", &error))?;
        self.synchronize_table_data()
            .map_err(|error| Self::storage_tx_error("refresh committed table data", &error))?;
        self.synchronize_catalog_registries()
            .map_err(|error| Self::storage_tx_error("refresh durable catalog registries", &error))
    }

    pub(crate) fn versioned_backend_transactions(&self) -> bool {
        self.storage
            .backend
            .as_ref()
            .is_some_and(|backend| backend.transaction_model().is_versioned())
    }

    pub(crate) fn current_lock_mark(&self) -> u32 {
        self.session
            .transactions
            .lock()
            .last()
            .map_or(0, |frame| frame.lock_mark)
    }

    /// Select the catalog/write view for an outermost SQL command. Versioned sessions retain private writes while advancing committed visibility. REPEATABLE READ and SERIALIZABLE retain a separate fixed data view at the first snapshot-bearing statement.
    pub(crate) fn prepare_explicit_statement_snapshot(
        &self,
        sets_transaction_snapshot: bool,
    ) -> Result<Option<crate::row_locks::ActiveTransactionSnapshot>, SQLError> {
        self.refresh_statement_catalogs()?;
        let selected = self.prepare_command_snapshot(sets_transaction_snapshot, true)?;
        sets_transaction_snapshot
            .then(|| self.activate_selected_statement_snapshot(selected))
            .transpose()
    }

    fn prepare_command_snapshot(
        &self,
        sets_transaction_snapshot: bool,
        advance_statement_baseline: bool,
    ) -> Result<Option<crate::row_locks::TransactionSnapshot>, SQLError> {
        let Some(backend) = self.storage.backend.as_ref() else {
            return Ok(None);
        };
        // A statement issued by a host callback while an outer statement is still executing must keep the outer statement's snapshot: replacing the backend read transaction underneath a running scan would mix snapshots or abort the outer cursor. Only the outermost statement of the session takes a fresh READ COMMITTED snapshot.
        if self
            .runtime
            .sql_execution_depth
            .load(std::sync::atomic::Ordering::Relaxed)
            > 1
            || self.session.row_lock_statements.lock().len() > 1
        {
            return Ok(None);
        }
        let _statement = self.lock_statement_gate();
        let mut stack = self.session.transactions.lock();
        let versioned = stack
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Versioned);
        let fixed_snapshot_already_set = stack
            .first()
            .is_some_and(|frame| frame.fixed_snapshot.is_some());
        let current_snapshot = stack.first().map(|frame| frame.snapshot_baseline.snapshot);
        if fixed_snapshot_already_set && !versioned {
            return Ok(current_snapshot);
        }
        if !versioned
            && !stack
                .first()
                .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Deferred)
        {
            return Ok(current_snapshot);
        }
        if !versioned
            && backend
                .transaction_has_written()
                .map_err(|error| Self::storage_tx_error("inspect statement snapshot", &error))?
        {
            return Ok(current_snapshot);
        }
        let establish_fixed_snapshot = !fixed_snapshot_already_set
            && sets_transaction_snapshot
            && stack.first().is_some_and(|frame| {
                matches!(
                    frame.characteristics.isolation,
                    uqa_sql::ast::TransactionIsolationLevel::RepeatableRead
                        | uqa_sql::ast::TransactionIsolationLevel::Serializable
                )
            });
        // Implicit BEGIN already selected the initial READ COMMITTED command view and matching baseline. Fixed isolation additionally retains its data view and, for SERIALIZABLE, admits the original participant.
        if !establish_fixed_snapshot
            && advance_statement_baseline
            && stack
                .first()
                .is_some_and(|frame| frame.implicit_statement && !frame.first_snapshot_set)
        {
            return Ok(current_snapshot);
        }
        self.release_backend_reader_before_lock_wait(&mut stack)?;
        if versioned
            && establish_fixed_snapshot
            && stack[0].characteristics.isolation
                == uqa_sql::ast::TransactionIsolationLevel::Serializable
        {
            self.retain_serializable_transaction_snapshot(&mut stack, backend.as_ref())?;
            return Ok(Some(stack[0].snapshot_baseline.snapshot));
        }
        let snapshot_gate = self
            .row_locks
            .begin_change_snapshot(&self.runtime.cancellation)?;
        if versioned {
            backend
                .refresh_transaction_snapshot(&self.runtime.cancellation)
                .map_err(|error| Self::storage_tx_error("refresh command snapshot", &error))?;
            self.refresh_command_catalog(backend.as_ref(), advance_statement_baseline)?;
        } else {
            self.replace_unwritten_backend_transaction(
                &mut stack,
                true,
                "refresh statement snapshot",
            )?;
        }
        if establish_fixed_snapshot {
            self.retain_fixed_transaction_snapshot(&mut stack, backend.as_ref())?;
        }
        let baseline = if advance_statement_baseline && !fixed_snapshot_already_set {
            snapshot_gate.transaction_baseline()
        } else {
            // Refreshing row-lock rechecks may advance the command's row-change journal position. The statement keeps its original XID horizon.
            snapshot_gate.baseline().map(|row_changes| {
                crate::row_locks::TransactionSnapshotBaseline {
                    row_changes,
                    snapshot: stack[0].snapshot_baseline.snapshot,
                }
            })
        };
        let baseline = match baseline {
            Ok(baseline) => baseline,
            Err(error) => {
                return Err(self.abort_failed_backend_transaction_replacement(
                    &mut stack,
                    backend.as_ref(),
                    error,
                ));
            }
        };
        if !fixed_snapshot_already_set && (advance_statement_baseline || !versioned) {
            stack[0].snapshot_baseline = baseline.clone();
            self.update_statement_row_lock_baseline(baseline.row_changes);
        }
        Ok(Some(stack[0].snapshot_baseline.snapshot))
    }

    fn refresh_command_catalog(
        &self,
        backend: &dyn uqa_storage::PersistentStorageBackend,
        advance_statement_baseline: bool,
    ) -> Result<(), SQLError> {
        // A lock recheck inside a command must preserve the command's own catalog publications, including a declaration that is not complete yet. Restore caches when a committed change became visible, or at the next command boundary; private writes alone do not require rebuilding every table.
        let keep_command_catalog = !advance_statement_baseline
            && backend
                .read_view_revision()
                .map_err(|error| Self::storage_tx_error("inspect command catalog view", &error))?
                .is_some_and(|current| {
                    self.epochs
                        .seen_storage_read_view
                        .lock()
                        .as_ref()
                        .is_some_and(|seen| {
                            current
                                .same_committed_catalog_state(seen, backend.tuple_version_marks())
                        })
                });
        if !keep_command_catalog {
            self.refresh_pinned_transaction_snapshot()
                .map_err(|error| Self::storage_tx_error("refresh command caches", &error))?;
        }
        Ok(())
    }

    /// Bind the storage-selected participant and data view to the same Engine row-change baseline. Common storage owns deferrable waiting and candidate selection; the adapter scopes only individual captures.
    fn retain_serializable_transaction_snapshot(
        &self,
        stack: &mut Vec<TransactionFrame>,
        backend: &dyn uqa_storage::PersistentStorageBackend,
    ) -> Result<(), SQLError> {
        use uqa_storage::{mvcc::SerializableSnapshotOptions, StorageBackendError};
        let session = backend.serializable_session().ok_or_else(|| {
            SQLError::Internal("versioned backend has no serializable session".into())
        })?;
        let characteristics = stack[0].characteristics;
        let mut candidate = None;
        session
            .establish_observed_serializable_snapshot(
                SerializableSnapshotOptions {
                    read_only: characteristics.read_only,
                    deferrable: characteristics.deferrable,
                },
                &mut |capture| {
                    let gate = self
                        .row_locks
                        .begin_change_snapshot(&self.runtime.cancellation)
                        .map_err(|error| StorageBackendError::backend("snapshot gate", error))?;
                    drop(candidate.take());
                    let baseline = gate.transaction_baseline().map_err(|error| {
                        StorageBackendError::backend("snapshot baseline", error)
                    })?;
                    let snapshot = self
                        .row_locks
                        .activate_transaction_snapshot(
                            self.session_id,
                            None,
                            Some(baseline.snapshot),
                        )
                        .map_err(|error| StorageBackendError::backend("snapshot horizon", error))?;
                    capture()?;
                    candidate = Some((baseline, snapshot));
                    Ok(())
                },
                &mut |wait| {
                    self.session.with_activity_wait(
                        uqa_sql::catalog::wait_events::BackendWait::SafeSnapshot,
                        wait,
                    )
                },
            )
            .map_err(|error| Self::storage_tx_error("admit serializable snapshot", &error))?;
        let (baseline, accepted) = candidate.ok_or_else(|| {
            SQLError::Internal(
                "serializable participant was admitted outside the Engine snapshot boundary".into(),
            )
        })?;
        let (snapshot, graph_snapshot) = self.capture_fixed_transaction_snapshot(stack, backend)?;
        // A safe candidate may predate commits completed while admission waited. Retain that data view before advancing the command/catalog view used for binding and private writes.
        let _snapshot_gate = self
            .row_locks
            .begin_change_snapshot(&self.runtime.cancellation)?;
        backend
            .refresh_transaction_snapshot(&self.runtime.cancellation)
            .map_err(|error| Self::storage_tx_error("refresh serializable command view", &error))?;
        self.refresh_pinned_transaction_snapshot()
            .map_err(|error| Self::storage_tx_error("refresh serializable caches", &error))?;
        self.install_fixed_transaction_snapshot(stack, snapshot, &graph_snapshot)?;
        stack[0]
            .virtual_transaction
            .as_ref()
            .ok_or_else(|| {
                SQLError::Internal("serializable snapshot has no outer transaction".into())
            })?
            .retain_first_snapshot(&accepted);
        stack[0].snapshot_baseline = baseline.clone();
        stack[0].first_snapshot_set = true;
        self.update_statement_row_lock_baseline(baseline.row_changes);
        Ok(())
    }

    /// Direct APIs enter the same first-snapshot boundary before taking mutation locks or staging private records. SQL statements already selected their snapshot before execution.
    pub(crate) fn prepare_serializable_transaction_snapshot(&self) -> Result<(), SQLError> {
        let needs_snapshot = self
            .session
            .transactions
            .lock()
            .first()
            .is_some_and(|frame| {
                frame.backend_mode == BackendTransactionMode::Versioned
                    && frame.characteristics.isolation
                        == uqa_sql::ast::TransactionIsolationLevel::Serializable
                    && frame.fixed_snapshot.is_none()
            });
        if needs_snapshot {
            self.prepare_explicit_statement_snapshot(true)?;
        }
        Ok(())
    }

    /// Keep the fixed data view and its graph resources in the outer transaction and every existing savepoint.
    fn retain_fixed_transaction_snapshot(
        &self,
        stack: &mut Vec<TransactionFrame>,
        backend: &dyn uqa_storage::PersistentStorageBackend,
    ) -> Result<(), SQLError> {
        let (snapshot, graph_snapshot) = self.capture_fixed_transaction_snapshot(stack, backend)?;
        self.install_fixed_transaction_snapshot(stack, snapshot, &graph_snapshot)
    }

    fn capture_fixed_transaction_snapshot(
        &self,
        stack: &mut Vec<TransactionFrame>,
        backend: &dyn uqa_storage::PersistentStorageBackend,
    ) -> Result<(FixedTransactionSnapshot, uqa_graph::PersistentGraphStore), SQLError> {
        if self.versioned_backend_transactions() {
            let boundary = backend.capture_committed_read_boundary().map_err(|error| {
                Self::storage_tx_error("retain catalog record boundary", &error)
            })?;
            stack[0].fixed_catalog_records = Some(boundary);
        }
        if backend.supports_concurrent_pinned_read_and_write() {
            let snapshot: std::sync::Arc<Engine> =
                self.open_retained_pinned_read_snapshot()?.into();
            let uqa_graph::GraphStoreHandle::Persistent(graph_store) =
                snapshot
                    .new_graph_store()
                    .map_err(|error| SQLError::Internal(error.to_string()))?
            else {
                return Err(SQLError::Internal(
                    "persistent snapshot has no graph storage".into(),
                ));
            };
            let graph_store = graph_store.retain_resource(snapshot.clone());
            Ok((FixedTransactionSnapshot::Pinned(snapshot), graph_store))
        } else {
            let snapshot = self.capture_detached_fixed_transaction_snapshot()?;
            let graphs = self.visible_graph_handles().map_err(|error| {
                uqa_execution::storage_errors::storage_error("select graph snapshot", &error)
            })?;
            let graph_snapshot = self.detach_graph_storage_snapshot(&graphs)?;
            self.restart_unwritten_backend_reader(stack)?;
            Ok((FixedTransactionSnapshot::Detached(snapshot), graph_snapshot))
        }
    }

    fn install_fixed_transaction_snapshot(
        &self,
        stack: &mut [TransactionFrame],
        snapshot: FixedTransactionSnapshot,
        graph_snapshot: &uqa_graph::PersistentGraphStore,
    ) -> Result<(), SQLError> {
        let catalog_baseline = self.capture_fixed_transaction_catalog_baseline()?;
        self.install_fixed_graph_snapshot(graph_snapshot)?;
        // FirstSnapshotSet belongs to the outer transaction even when
        // the first read occurs inside an existing SQL savepoint. Those
        // savepoints must restore the fixed graph view, not a live view.
        let graph_overlay = self.session.state.read().graph_overlay.clone();
        for (index, frame) in stack.iter_mut().enumerate() {
            if index != 0 {
                frame
                    .session_snapshot
                    .values
                    .graph_overlay
                    .clone_from(&graph_overlay);
            }
            for savepoint in &mut frame.savepoints {
                savepoint
                    .session_snapshot
                    .values
                    .graph_overlay
                    .clone_from(&graph_overlay);
            }
        }
        let frame = stack.first_mut().ok_or_else(|| {
            SQLError::Internal("fixed snapshot transaction frame disappeared".into())
        })?;
        frame.fixed_snapshot = Some(snapshot);
        frame.fixed_catalog_baseline = Some(catalog_baseline);
        Ok(())
    }

    /// Restart an unwritten backend transaction without pinning or reloading caches. The logical transaction and its detached snapshot stay open while rollback-journal storage releases its reader lock.
    fn restart_unwritten_backend_reader(
        &self,
        stack: &mut Vec<TransactionFrame>,
    ) -> Result<(), SQLError> {
        let backend = self.storage.backend.as_ref().ok_or_else(|| {
            SQLError::Internal("restarting a backend reader requires persistent storage".into())
        })?;
        if stack.is_empty()
            || backend
                .transaction_has_written()
                .map_err(|error| Self::storage_tx_error("inspect backend reader", &error))?
        {
            return Err(SQLError::Internal(
                "restarting a backend reader requires an open transaction without writes".into(),
            ));
        }
        if let Err(error) = backend.rollback_transaction() {
            let failure = Self::storage_tx_error("release backend reader", &error);
            return Err(self.abort_failed_backend_transaction_replacement(
                stack,
                backend.as_ref(),
                failure,
            ));
        }
        if let Err(error) = backend.begin_read_transaction() {
            let failure = Self::storage_tx_error("restart backend reader transaction", &error);
            return Err(self.abort_failed_backend_transaction_replacement(
                stack,
                backend.as_ref(),
                failure,
            ));
        }
        stack[0].backend_mode = BackendTransactionMode::Deferred;
        Ok(())
    }

    pub(crate) fn prepare_transaction_lock_wait(&self) -> Result<(), SQLError> {
        self.release_backend_reader_before_lock_wait(&mut self.session.transactions.lock())
    }

    pub(crate) fn temporary_relation_lock_marks(&self) -> Result<(u32, u32), SQLError> {
        let mut stack = self.session.transactions.lock();
        let frame = stack.last_mut().ok_or_else(|| {
            SQLError::Internal("temporary relation lock requires an open transaction".into())
        })?;
        let keep_mark = frame.lock_mark;
        let mark = frame.next_lock_mark;
        frame.next_lock_mark = mark
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("transaction lock mark exhausted".into()))?;
        if mark <= keep_mark {
            return Err(SQLError::Internal(
                "temporary relation lock requires a newer mark".into(),
            ));
        }
        Ok((keep_mark, mark))
    }

    fn release_backend_reader_before_lock_wait(
        &self,
        stack: &mut Vec<TransactionFrame>,
    ) -> Result<(), SQLError> {
        if self
            .storage
            .backend
            .as_ref()
            .is_some_and(|backend| !backend.supports_concurrent_pinned_read_and_write())
        {
            // A committing writer can own the logical lock while waiting for
            // SQLite readers. Never retain our reader while waiting for it.
            self.restart_unwritten_backend_reader(stack)?;
        }
        Ok(())
    }

    pub(crate) fn open_independent_pinned_read_snapshot(&self) -> Result<Box<Engine>, SQLError> {
        self.pin_read_snapshot(self.new_internal_read_session())
    }

    pub(crate) fn open_retained_pinned_read_snapshot(&self) -> Result<Box<Engine>, SQLError> {
        let snapshot = if self.versioned_backend_transactions() {
            self.new_internal_retained_read_session()
        } else {
            self.new_internal_read_session()
        };
        self.pin_read_snapshot(snapshot)
    }

    fn pin_read_snapshot(
        &self,
        snapshot: uqa_storage::StorageBackendResult<Engine>,
    ) -> Result<Box<Engine>, SQLError> {
        let snapshot = snapshot.map_err(|error| {
            SQLError::Internal(format!("open fixed transaction snapshot session: {error}"))
        })?;
        let backend = snapshot.storage.backend.as_ref().ok_or_else(|| {
            SQLError::Internal("fixed transaction snapshot requires persistent storage".into())
        })?;
        backend.begin_read_transaction().map_err(|error| {
            SQLError::Internal(format!("begin fixed transaction snapshot: {error}"))
        })?;
        if let Err(error) = snapshot.refresh_pinned_transaction_snapshot() {
            let rollback = backend.rollback_transaction();
            return Err(match rollback {
                Ok(()) => SQLError::Internal(format!("pin fixed transaction snapshot: {error}")),
                Err(rollback_error) => SQLError::Internal(format!(
                    "pin fixed transaction snapshot: {error}; rollback also failed: {rollback_error}"
                )),
            });
        }
        let lifetimes = self
            .storage
            .tables
            .read()
            .iter()
            .map(|(relation, table)| {
                (
                    relation.clone(),
                    (table.lifecycle_id(), table.storage_generation()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        for (relation, table) in snapshot.storage.tables.read().iter() {
            if let Some((lifecycle_id, storage_generation)) = lifetimes.get(relation) {
                if *storage_generation == table.storage_generation() {
                    table
                        .lifecycle_id
                        .store(*lifecycle_id, std::sync::atomic::Ordering::Release);
                }
            }
        }
        Ok(Box::new(snapshot))
    }

    pub(crate) fn refresh_explicit_statement_snapshot(&self) -> Result<(), SQLError> {
        self.prepare_command_snapshot(false, false).map(|_| ())
    }

    pub(crate) fn prepare_explicit_transaction_writer(&self) -> Result<bool, SQLError> {
        let _statement = self.lock_statement_gate();
        self.prepare_serializable_transaction_snapshot()?;
        self.prepare_transaction_writer()
    }

    /// Prepare storage for a write that waited for no lock and whose records no other transaction can have written, as the write of a row at an identity that was never used. The storage target then needs no refresh; a deferred frame is promoted to a writer as for any other write.
    pub(crate) fn prepare_unrefreshed_transaction_writer(&self) -> Result<bool, SQLError> {
        let _statement = self.lock_statement_gate();
        self.prepare_serializable_transaction_snapshot()?;
        self.promote_transaction_writer(false)
    }

    /// Prepare storage from the active statement or one of its workers without reentering the parent's thread-owned gate.
    pub(crate) fn prepare_transaction_writer(&self) -> Result<bool, SQLError> {
        self.promote_transaction_writer(true)
    }

    fn promote_transaction_writer(&self, refresh: bool) -> Result<bool, SQLError> {
        let mut stack = self.session.transactions.lock();
        if let Some(outer) = stack.first_mut() {
            outer.select_original_data(self)?;
        }
        let promoted = if stack
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Versioned)
        {
            drop(stack);
            if refresh {
                // Keep private catalog publications and the retained source snapshot while refreshing the storage target after logical lock waits.
                self.storage
                    .backend
                    .as_ref()
                    .expect("versioned transaction frame requires a backend")
                    .refresh_transaction_snapshot(&self.runtime.cancellation)
                    .map_err(|error| Self::storage_tx_error("refresh write target", &error))?;
            }
            stack = self.session.transactions.lock();
            false
        } else if stack
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Deferred)
        {
            self.promote_deferred_transaction_frame(&mut stack)?;
            true
        } else {
            false
        };
        // Physical writer admission does not change SQL transaction characteristics. A permitted catalog destination or maintenance operation can write while SQL remains read-only.
        for frame in stack.iter_mut() {
            frame.intent = TransactionIntent::ReadWrite;
        }
        Ok(promoted)
    }

    pub(crate) fn backend_transaction_is_deferred(&self) -> bool {
        self.session
            .transactions
            .lock()
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Deferred)
    }

    /// Before a deferred writer statement reports a catalog lookup miss, wait for any backend writer that may have committed without publishing its in-process epoch yet, then refresh the `READ COMMITTED` snapshot without retaining writer ownership. The transient lock mark preserves row-lock-before-writer ordering for query-bearing commands.
    pub(crate) fn fence_catalog_writer_and_refresh_snapshot(&self) -> Result<(), SQLError> {
        if self.versioned_backend_transactions() {
            return self.refresh_explicit_statement_snapshot();
        }
        if !self.backend_transaction_is_deferred() {
            return Ok(());
        }
        self.prepare_transaction_lock_wait()?;
        let (keep_mark, fence_mark) = self.temporary_relation_lock_marks()?;
        let fence = self.row_locks.acquire_relation(
            self.session_id,
            self.row_locks.backend_writer_key(),
            crate::row_locks::RelationLockMode::AccessExclusive,
            fence_mark,
            &self.runtime.cancellation,
        );
        self.row_locks
            .release_mark_above(self.session_id, keep_mark);
        fence?;
        self.refresh_explicit_statement_snapshot()
    }

    fn promote_deferred_transaction_frame(
        &self,
        stack: &mut Vec<TransactionFrame>,
    ) -> Result<(), SQLError> {
        if !stack
            .first()
            .is_some_and(|frame| frame.backend_mode == BackendTransactionMode::Deferred)
        {
            return Ok(());
        }
        // The physical writer lives until the outer transaction ends, so its logical registration must survive ROLLBACK TO SAVEPOINT and an error rollback that releases the current savepoint's lock mark.
        let mark = stack.first().map_or(0, |frame| frame.begin_lock_mark);
        self.release_backend_reader_before_lock_wait(stack)?;
        self.acquire_backend_writer_lock(mark)?;
        if self.storage.backend.is_none() {
            if let Some(frame) = stack.first_mut() {
                frame.backend_mode = BackendTransactionMode::Writer;
            }
            return Ok(());
        }
        self.replace_unwritten_backend_transaction(
            stack,
            false,
            "promote explicit transaction to writer",
        )
    }

    pub(super) fn prepare_notification_writer(
        &self,
        stack: &mut Vec<TransactionFrame>,
    ) -> Result<(), SQLError> {
        let Some(backend) = self
            .storage
            .backend
            .as_ref()
            .filter(|backend| !backend.transaction_model().is_versioned())
        else {
            return Ok(());
        };
        let Some(frame) = stack.last() else {
            return Ok(());
        };
        if !self.prepares_persistent_notification(frame)
            || backend.transaction_has_written().map_err(|error| {
                Self::storage_tx_error("inspect notification publication writer", &error)
            })?
        {
            return Ok(());
        }
        // SQL read-only validation precedes this auxiliary writer reservation. No user statement is rerun, and the original session's detached SQL snapshot remains retained until completion.
        self.restart_unwritten_backend_reader(stack)?;
        if let Err(error) = self.acquire_backend_writer_lock(0) {
            return Err(match self.rollback_transaction_frame(stack) {
                Ok(()) => error,
                Err(rollback) => Self::rollback_cleanup_error(
                    &rollback,
                    format!("{error}; notification writer rollback also failed: {rollback}"),
                ),
            });
        }
        self.replace_unwritten_backend_transaction(stack, false, "reserve notification publication")
    }

    fn replace_unwritten_backend_transaction(
        &self,
        stack: &mut Vec<TransactionFrame>,
        deferred: bool,
        action: &str,
    ) -> Result<(), SQLError> {
        let Some(backend) = self.storage.backend.as_ref() else {
            return Err(SQLError::Internal(format!(
                "{action} requires persistent storage"
            )));
        };
        let written = backend
            .transaction_has_written()
            .map_err(|error| Self::storage_tx_error(&format!("inspect {action}"), &error))?;
        if stack.is_empty() || written {
            return Err(SQLError::Internal(format!(
                "{action} requires an open transaction without storage writes"
            )));
        }
        // INSERT/COPY reserve document IDs while staging rows, before taking
        // the backend writer. Both key-lock rechecks and writer promotion can
        // rebuild table handles after a concurrent commit, from physical rows
        // that do not yet include those reservations. Preserve them for the
        // same physical table lifetime, never across DROP/recreate. Actual
        // transaction/savepoint rollback uses its separate restoration path.
        let reservations = self
            .storage
            .tables
            .read()
            .values()
            .map(|table| (table.storage_generation(), *table.next_id.read()))
            .collect::<BTreeMap<_, _>>();
        if let Err(error) = backend.rollback_transaction() {
            let failure = Self::storage_tx_error(action, &error);
            return Err(self.abort_failed_backend_transaction_replacement(
                stack,
                backend.as_ref(),
                failure,
            ));
        }
        let begin = if deferred {
            backend.begin_read_transaction()
        } else {
            backend.begin_transaction()
        };
        if let Err(error) = begin {
            let failure = Self::storage_tx_error(action, &error);
            return Err(self.abort_failed_backend_transaction_replacement(
                stack,
                backend.as_ref(),
                failure,
            ));
        }
        // Writer promotion materializes every logical savepoint in creation order: each frame's own nested-BEGIN savepoint precedes the user savepoints declared inside that frame, and inner frames follow their parents. A refreshed read transaction keeps them logical.
        let mut storage_savepoints = Vec::new();
        if !deferred {
            for frame in stack.iter() {
                if let Some(savepoint) = frame.storage_savepoint {
                    storage_savepoints.push(savepoint);
                }
                storage_savepoints.extend(
                    frame
                        .savepoints
                        .iter()
                        .map(|savepoint| savepoint.storage_savepoint),
                );
            }
        }
        for storage_savepoint in storage_savepoints {
            if let Err(error) = backend.savepoint(storage_savepoint) {
                let failure = SQLError::Internal(format!(
                    "recreate storage savepoint after {action} failed: {error}"
                ));
                return Err(self.abort_failed_backend_transaction_replacement(
                    stack,
                    backend.as_ref(),
                    failure,
                ));
            }
        }
        if let Err(error) = self.refresh_pinned_transaction_snapshot() {
            let failure = SQLError::Internal(format!("refresh after {action} failed: {error}"));
            return Err(self.abort_failed_backend_transaction_replacement(
                stack,
                backend.as_ref(),
                failure,
            ));
        }
        for table in self.storage.tables.read().values() {
            if let Some(reserved) = reservations.get(&table.storage_generation()) {
                let mut next = table.next_id.write();
                *next = (*next).max(*reserved);
            }
        }
        stack[0].backend_mode = if deferred {
            BackendTransactionMode::Deferred
        } else {
            BackendTransactionMode::Writer
        };
        Ok(())
    }

    fn abort_failed_backend_transaction_replacement(
        &self,
        stack: &mut Vec<TransactionFrame>,
        backend: &dyn uqa_storage::PersistentStorageBackend,
        failure: SQLError,
    ) -> SQLError {
        let failure = if backend.in_transaction() {
            match backend.rollback_transaction() {
                Ok(()) => failure,
                Err(rollback_error) => SQLError::Internal(format!(
                    "{failure}; replacement rollback also failed: {rollback_error}"
                )),
            }
        } else {
            failure
        };
        self.recover_failed_transaction_finish(stack, false, failure)
    }
}
