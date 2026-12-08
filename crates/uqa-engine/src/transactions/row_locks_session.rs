//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session-level integration between the SQL transaction stack and the row-lock manager: typed-mutation locking, statement-scoped recheck contexts, and change publication for tuple-local rechecks.

use super::{
    BackendTransactionMode, Engine, SQLError, TransactionIntent, TransactionRowChange,
    TransactionScope,
};

impl Engine {
    fn ensure_row_mutation_allowed(&self, table: &str) -> Result<(), SQLError> {
        if self.current_transaction_is_read_only()
            && self
                .table_persistence(table)
                .map_err(|error| {
                    SQLError::Internal(format!(
                        "resolve read-only row mutation target `{table}`: {error}"
                    ))
                })?
                .is_some_and(|persistence| {
                    persistence != uqa_sql::ast::RelationPersistence::Temporary
                })
        {
            return Err(SQLError::Routine {
                sqlstate: "25006".into(),
                message: "cannot execute row mutation in a read-only transaction".into(),
            });
        }
        Ok(())
    }

    /// Keep the row mutation transaction boundary after SQL has acquired its chosen tuple-lock strength. Existing temporary rows retain their read-only transaction permission without taking a stronger lock.
    pub(crate) fn with_prepared_row_write_transaction<R>(
        &self,
        table: &str,
        f: impl FnOnce(&Self) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.with_implicit_transaction_mutation(|engine| {
            engine.ensure_row_mutation_allowed(table)?;
            engine.prepare_explicit_transaction_writer()?;
            f(engine)
        })
    }

    /// Run one typed row mutation with the same relation/tuple locking order as SQL DML: logical locks first, backend-writer promotion second. This prevents typed APIs from bypassing `SELECT ... FOR UPDATE` and avoids a writer/row-lock inversion while waiting for another transaction.
    pub(crate) fn with_implicit_row_write_transaction<R>(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
        f: impl FnOnce(&Self) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.row_write_transaction(table, Some((doc_id, strength)), true, f)
    }

    /// Run a typed row write whose generated columns and expression-index keys evaluate SQL expressions. The evaluation runs under the session's statement thread context, entered inside the row-write transaction so its transaction clock is the start of any implicit transaction the write opens.
    pub(crate) fn with_evaluating_row_write_transaction<R>(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
        f: impl FnOnce(&Self) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.with_implicit_row_write_transaction(table, doc_id, strength, |engine| {
            let _statement_thread = engine.statement_thread_context().enter();
            f(engine)
        })
    }

    /// Run the write of an inserted row. One that may replace a row locks it as any typed row mutation does.
    ///
    /// A new row takes no lock of its own. No other transaction can address its identity before this one commits: a supplied identity is a unique key whose value this transaction has reserved, a generated one was reserved for the row, and a versioned transaction keeps the row private until it commits. `PostgreSQL` likewise locks no tuple it inserts and makes no session wait for a row that session cannot see. The row may still be written over the revision a deleted row left, which the write must expect as it stands now, so the storage target is refreshed unless the identity was never used.
    pub(crate) fn with_inserted_row_write_transaction<R>(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
        f: impl FnOnce(&Self) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        if inserted.is_vacant() && self.versioned_backend_transactions() {
            return self.row_write_transaction(table, None, !inserted.is_unused(), f);
        }
        self.with_implicit_row_write_transaction(
            table,
            doc_id,
            uqa_sql::ast::LockStrength::ForUpdate,
            f,
        )
    }

    /// `row` is the tuple to lock before the write, and `refresh` says whether the write needs the latest committed state, as it does after a lock that may have waited for a writer that has since committed.
    fn row_write_transaction<R>(
        &self,
        table: &str,
        row: Option<(uqa_core::DocId, uqa_sql::ast::LockStrength)>,
        refresh: bool,
        f: impl FnOnce(&Self) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        let _statement = self.lock_statement_gate();
        if self.storage.backend.is_none() && self.transaction_depth() == 0 {
            self.ensure_row_mutation_allowed(table)?;
            return f(self);
        }
        let operation = || {
            self.ensure_row_mutation_allowed(table)?;
            self.prepare_serializable_transaction_snapshot()?;
            self.lock_relation(table, crate::row_locks::RelationLockMode::RowExclusive)?;
            if let Some((doc_id, strength)) = row {
                match self.lock_row(
                    table,
                    doc_id,
                    strength,
                    uqa_sql::ast::LockWait::Block,
                    table,
                )? {
                    crate::row_locks::LockAcquire::Granted { .. } => {}
                    crate::row_locks::LockAcquire::Skipped => {
                        return Err(SQLError::Internal(
                            "blocking typed row mutation unexpectedly skipped a row".into(),
                        ));
                    }
                }
            }
            if refresh {
                self.prepare_explicit_transaction_writer()?;
            } else {
                self.prepare_unrefreshed_transaction_writer()?;
            }
            f(self)
        };
        if self.transaction_depth() != 0 {
            return self.run_existing_transaction_operation(operation, std::convert::identity);
        }
        let scope = TransactionScope::begin_implicit_statement(self, false)?;
        self.run_transaction_scope(scope, |_| operation(), std::convert::identity)
    }

    fn row_lock_table_name(&self, table: &str) -> Result<String, SQLError> {
        self.try_resolve_table_name(table)
            .map_err(|error| {
                SQLError::Internal(format!("resolve row-lock table `{table}`: {error}"))
            })
            .map(|resolved| resolved.unwrap_or_else(|| table.to_string()))
    }

    pub(crate) fn row_lock_change_requires_recheck(&self) -> Result<bool, SQLError> {
        let Some(backend) = self.storage.backend.as_ref() else {
            return Ok(true);
        };
        if self.storage.provider.is_none() {
            return Ok(false);
        }
        if backend.transaction_model().is_versioned() {
            return Ok(true);
        }
        let stack = self.session.transactions.lock();
        let deferred_reader = stack.first().is_some_and(|frame| {
            frame.intent == TransactionIntent::ReadOnly
                || frame.backend_mode == BackendTransactionMode::Deferred
        });
        drop(stack);
        if !deferred_reader {
            return Ok(false);
        }
        backend
            .transaction_has_written()
            .map(|written| !written)
            .map_err(|error| Self::storage_tx_error("inspect row-lock recheck snapshot", &error))
    }

    pub(crate) fn lock_row(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
        wait: uqa_sql::ast::LockWait,
        display_name: &str,
    ) -> Result<crate::row_locks::LockAcquire, SQLError> {
        self.acquire_row_lock(table, doc_id, strength, wait, display_name)
            .map(|(_, outcome)| outcome)
    }

    pub(super) fn acquire_row_lock(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
        wait: uqa_sql::ast::LockWait,
        display_name: &str,
    ) -> Result<(crate::row_locks::RowLockKey, crate::row_locks::LockAcquire), SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        let key = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&canonical),
            doc_id,
        };
        let (mark, xid) = self
            .session
            .transactions
            .lock()
            .last()
            .map_or((0, None), |frame| (frame.lock_mark, frame.active_xid()));
        let request = crate::row_locks::LockRequest {
            session_id: self.session_id,
            key,
            strength,
            mark,
            wait,
            cancel: &self.runtime.cancellation,
            relation: display_name,
        };
        let outcome = self.row_locks.acquire_transaction_row(
            &request,
            xid,
            || self.row_wait_target(&canonical, doc_id),
            || self.assign_tuple_xid_in_frame(),
        )?;
        Ok((key, outcome))
    }

    /// Refresh a named parameter after obtaining its transaction-retained logical lock. Execution workers already belong to the parent command, so this adapter must not reenter its thread-owned statement gate.
    pub(crate) fn lock_scoring_parameter_write(&self, name: &str) -> Result<(), SQLError> {
        let Some(backend) = self
            .storage
            .backend
            .as_ref()
            .filter(|backend| backend.transaction_model().is_versioned())
        else {
            return Ok(());
        };
        if self.transaction_depth() == 0 {
            return Err(SQLError::Internal(
                "scoring parameter writes require an active transaction".into(),
            ));
        }
        self.row_locks.acquire(&crate::row_locks::LockRequest {
            session_id: self.session_id,
            key: crate::row_locks::RowLockKey {
                table: self.row_locks.scoring_parameters_key(name),
                doc_id: 0,
            },
            strength: uqa_sql::ast::LockStrength::ForUpdate,
            mark: self.current_lock_mark(),
            wait: uqa_sql::ast::LockWait::Block,
            cancel: &self.runtime.cancellation,
            relation: name,
        })?;
        backend
            .refresh_transaction_snapshot(&self.runtime.cancellation)
            .map_err(|error| Self::storage_tx_error("refresh scoring parameters", &error))
    }

    pub(crate) fn reserve_document_id_candidate(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<crate::row_locks::LockAcquire, SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        self.reserve_storage_identity_candidate(
            table,
            crate::row_locks::RowLockKey {
                table: self.row_locks.document_identity_key(&canonical),
                doc_id,
            },
        )
    }

    pub(crate) fn reserve_storage_identity_candidate(
        &self,
        table: &str,
        key: crate::row_locks::RowLockKey,
    ) -> Result<crate::row_locks::LockAcquire, SQLError> {
        self.row_locks.acquire(&crate::row_locks::LockRequest {
            session_id: self.session_id,
            key,
            strength: uqa_sql::ast::LockStrength::ForUpdate,
            mark: self.current_lock_mark(),
            wait: uqa_sql::ast::LockWait::SkipLocked,
            cancel: &self.runtime.cancellation,
            relation: table,
        })
    }

    pub(crate) fn lock_key_reservation(
        &self,
        digest: [u8; 32],
        display_name: &str,
    ) -> Result<crate::row_locks::LockAcquire, SQLError> {
        let retained = self.row_locks.retain_key_reservation(digest);
        let key = crate::row_locks::RowLockKey {
            table: retained.table_key(),
            doc_id: 0,
        };
        self.row_locks.acquire(&crate::row_locks::LockRequest {
            session_id: self.session_id,
            key,
            strength: uqa_sql::ast::LockStrength::ForUpdate,
            mark: self.current_lock_mark(),
            wait: uqa_sql::ast::LockWait::Block,
            cancel: &self.runtime.cancellation,
            relation: display_name,
        })
    }

    pub(crate) fn lock_key_reservations(
        &self,
        keys: &[[u8; 32]],
        display_name: &str,
    ) -> Result<Vec<crate::row_locks::LockAcquire>, SQLError> {
        let mark = self.current_lock_mark();
        let retained = keys
            .iter()
            .map(|key| self.row_locks.retain_key_reservation(*key))
            .collect::<Vec<_>>();
        let requests = retained
            .iter()
            .map(|identity| crate::row_locks::LockRequest {
                session_id: self.session_id,
                key: crate::row_locks::RowLockKey {
                    table: identity.table_key(),
                    doc_id: 0,
                },
                strength: uqa_sql::ast::LockStrength::ForUpdate,
                mark,
                wait: uqa_sql::ast::LockWait::Block,
                cancel: &self.runtime.cancellation,
                relation: display_name,
            })
            .collect::<Vec<_>>();
        self.row_locks.acquire_batch(&requests)
    }

    pub(crate) fn lock_relation(
        &self,
        table: &str,
        mode: crate::row_locks::RelationLockMode,
    ) -> Result<(), SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        self.row_locks.acquire_relation(
            self.session_id,
            self.sql_relation_lock_key(&canonical)?,
            mode,
            self.current_lock_mark(),
            &self.runtime.cancellation,
        )
    }

    pub(crate) fn temporary_relation_lock(
        &self,
        table: &str,
        mode: crate::row_locks::RelationLockMode,
    ) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        self.prepare_transaction_lock_wait()?;
        self.row_locks.acquire_scoped_relation(
            self.session_id,
            self.sql_relation_lock_key(&canonical)?,
            mode,
            self.temporary_relation_lock_marks()?,
            &self.runtime.cancellation,
        )
    }

    /// Whether the open transaction of this session already changed or rewrote the row itself. Such a row's current image is authoritative for this session, so cross-process verification must not replace it with the older committed image.
    pub(crate) fn row_changed_in_open_transaction(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<bool, SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        let key = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&canonical),
            doc_id,
        };
        Ok(self.session.transactions.lock().iter().any(|frame| {
            frame.row_changes.iter().any(|change| {
                change.pending.key == key
                    || matches!(
                        change.pending.kind,
                        crate::row_locks::PendingRowChangeKind::Rewrite(successor)
                            if successor == key
                    )
            })
        }))
    }

    /// The row identity a committed primary-key rewrite moved `doc_id` to, following chained rewrites to the final identity. `None` when the row keeps its identity in the latest committed state visible to the lock manager. Rewrites are recorded only while a lock or observer keeps them alive, which covers every DML statement waiting on the row.
    pub(crate) fn committed_row_successor(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<crate::row_locks::RowChangeTarget, SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        self.row_locks.row_successor_after(
            &canonical,
            doc_id,
            &self.row_lock_snapshot_change_baseline()?,
        )
    }

    pub(crate) fn committed_physical_row_successor(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<crate::row_locks::PhysicalRowChangeTarget, SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        self.row_locks.physical_row_successor_after(
            &canonical,
            doc_id,
            &self.row_lock_snapshot_change_baseline()?,
        )
    }

    pub(crate) fn row_lock_table_for_hash(&self, table_hash: u64) -> Result<String, SQLError> {
        let tables = self.storage.tables.read();
        let mut matches = tables
            .keys()
            .map(uqa_storage::RelationIdentity::qualified_name)
            .filter(|table| {
                crate::row_locks::RowLockManager::stable_table_hash(table) == table_hash
            });
        let table = matches.next().ok_or_else(|| {
            SQLError::Internal(format!(
                "row-change successor refers to unknown relation hash {table_hash}"
            ))
        })?;
        if matches.next().is_some() {
            return Err(SQLError::Internal(format!(
                "row-change successor relation hash {table_hash} is ambiguous"
            )));
        }
        Ok(table)
    }

    fn deferred_foreign_key_checks_for_row(
        &self,
        table: &str,
        row: crate::row_locks::RowLockKey,
        rewrite: Option<(&crate::Document, &crate::Document)>,
    ) -> Result<Vec<crate::DeferredForeignKeyCheck>, SQLError> {
        let firing_relation =
            crate::RelationIdentity::from_legacy_name(table).map_err(|error| {
                SQLError::Internal(format!(
                    "decode deferred foreign-key firing relation '{table}': {error}"
                ))
            })?;
        let foreign_keys = self.foreign_keys_in_execution(table).map_err(|error| {
            SQLError::Internal(format!(
                "read deferred foreign keys for table `{table}`: {error}"
            ))
        })?;
        let mut checks = Vec::new();
        for foreign_key in foreign_keys {
            if rewrite.is_some_and(|(old_document, new_document)| {
                foreign_key.local_columns.iter().all(|column| {
                    old_document
                        .get(column)
                        .cloned()
                        .unwrap_or(crate::Value::Null)
                        == new_document
                            .get(column)
                            .cloned()
                            .unwrap_or(crate::Value::Null)
                })
            }) {
                continue;
            }
            if foreign_key.enforced && self.foreign_key_is_deferred(table, &foreign_key)? {
                checks.push(crate::DeferredForeignKeyCheck {
                    constraint: self.foreign_key_constraint_identity(table, &foreign_key)?,
                    firing_relation: firing_relation.clone(),
                    row: Some(row),
                    referenced_values: None,
                });
            }
        }
        Ok(checks)
    }

    fn note_row_change(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        kind: crate::row_locks::PendingRowChangeKind,
    ) -> Result<(), SQLError> {
        let canonical = self.row_lock_table_name(table)?;
        let key = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&canonical),
            doc_id,
        };
        let source_generation = self.require_table(&canonical)?.storage_generation();
        let mut stack = self.session.transactions.lock();
        let pending = crate::row_locks::PendingRowChange { key, kind };
        if let Some(frame) = stack.last_mut() {
            let change = TransactionRowChange {
                pending,
                source_generation,
                successor_generation: None,
                query_origin: self
                    .session_execution_view()
                    .transaction_snapshot_identity(),
            };
            frame.row_changes.push(change);
            self.follow_row_change(&mut stack, &change)
        } else {
            drop(stack);
            let publication = self
                .row_locks
                .begin_change_publication(&self.runtime.cancellation)?;
            let result = self
                .row_locks
                .publish_row_changes(self.session_id, [pending]);
            drop(publication);
            result
        }
    }

    pub(crate) fn note_row_inserted(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<(), SQLError> {
        self.note_row_change(
            table,
            doc_id,
            crate::row_locks::PendingRowChangeKind::Insert,
        )
    }

    pub(crate) fn note_row_changed(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<(), SQLError> {
        self.note_row_change(
            table,
            doc_id,
            crate::row_locks::PendingRowChangeKind::Update,
        )
    }

    pub(crate) fn note_row_deleted(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<(), SQLError> {
        self.note_row_change(
            table,
            doc_id,
            crate::row_locks::PendingRowChangeKind::Delete,
        )
    }

    pub(crate) fn defer_inserted_foreign_key_checks(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<(), SQLError> {
        if self.session.transactions.lock().is_empty() {
            return Ok(());
        }
        let canonical = self.row_lock_table_name(table)?;
        let row = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&canonical),
            doc_id,
        };
        let checks = self.deferred_foreign_key_checks_for_row(&canonical, row, None)?;
        if let Some(frame) = self.session.transactions.lock().last_mut() {
            frame.deferred_foreign_key_checks.extend(checks);
        }
        Ok(())
    }

    pub(crate) fn defer_rewritten_foreign_key_checks(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        old_document: Option<&crate::Document>,
        new_document: &crate::Document,
    ) -> Result<(), SQLError> {
        if self.session.transactions.lock().is_empty() {
            return Ok(());
        }
        let canonical = self.row_lock_table_name(table)?;
        let row = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&canonical),
            doc_id,
        };
        let rewrite = old_document.map(|old_document| (old_document, new_document));
        let checks = self.deferred_foreign_key_checks_for_row(&canonical, row, rewrite)?;
        if let Some(frame) = self.session.transactions.lock().last_mut() {
            frame.deferred_foreign_key_checks.extend(checks);
        }
        Ok(())
    }

    /// Defer the check of a referencing row that a change to a referenced row fired, under the constraint whose deferral governs it.
    pub(crate) fn defer_foreign_key_check(
        &self,
        event: super::DeferredReferencedKey<'_>,
        row_table: &str,
        doc_id: uqa_core::DocId,
        values: std::sync::Arc<[crate::Value]>,
    ) -> Result<(), SQLError> {
        let canonical_row_table = self.row_lock_table_name(row_table)?;
        let check = crate::DeferredForeignKeyCheck {
            constraint: self.referenced_key_constraint_identity(&event)?,
            firing_relation: self.deferred_firing_relation(event.firing_table)?,
            row: Some(crate::row_locks::RowLockKey {
                table: self.row_locks.table_key(&canonical_row_table),
                doc_id,
            }),
            referenced_values: Some(values),
        };
        let mut stack = self.session.transactions.lock();
        let frame = stack.last_mut().ok_or_else(|| {
            SQLError::Internal("deferred foreign-key check outside a transaction".into())
        })?;
        frame.deferred_foreign_key_checks.push(check);
        Ok(())
    }

    fn deferred_firing_relation(
        &self,
        firing_table: &str,
    ) -> Result<crate::RelationIdentity, SQLError> {
        let canonical_firing_table = self.row_lock_table_name(firing_table)?;
        crate::RelationIdentity::from_legacy_name(&canonical_firing_table).map_err(|error| {
            SQLError::Internal(format!(
                "decode deferred foreign-key firing relation '{canonical_firing_table}': {error}"
            ))
        })
    }

    pub(crate) fn defer_foreign_key_parent_event(
        &self,
        event: super::DeferredReferencedKey<'_>,
    ) -> Result<(), SQLError> {
        let check = crate::DeferredForeignKeyCheck {
            constraint: self.referenced_key_constraint_identity(&event)?,
            firing_relation: self.deferred_firing_relation(event.firing_table)?,
            row: None,
            referenced_values: None,
        };
        let mut stack = self.session.transactions.lock();
        let frame = stack.last_mut().ok_or_else(|| {
            SQLError::Internal("deferred foreign-key event outside a transaction".into())
        })?;
        frame.deferred_foreign_key_checks.push(check);
        Ok(())
    }

    pub(crate) fn note_row_rewritten_between_tables(
        &self,
        old_table: &str,
        old_doc_id: uqa_core::DocId,
        new_table: &str,
        new_doc_id: uqa_core::DocId,
    ) -> Result<(), SQLError> {
        let old_table = self.row_lock_table_name(old_table)?;
        let new_table = self.row_lock_table_name(new_table)?;
        let old = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&old_table),
            doc_id: old_doc_id,
        };
        let new = crate::row_locks::RowLockKey {
            table: self.row_locks.table_key(&new_table),
            doc_id: new_doc_id,
        };
        let source_generation = self.require_table(&old_table)?.storage_generation();
        let successor_generation = self.require_table(&new_table)?.storage_generation();
        let mut stack = self.session.transactions.lock();
        let pending = crate::row_locks::PendingRowChange {
            key: old,
            kind: crate::row_locks::PendingRowChangeKind::Rewrite(new),
        };
        if let Some(frame) = stack.last_mut() {
            for check in &mut frame.deferred_foreign_key_checks {
                if check.row == Some(old) {
                    check.row = Some(new);
                }
            }
            let change = TransactionRowChange {
                pending,
                source_generation,
                successor_generation: Some(successor_generation),
                query_origin: self
                    .session_execution_view()
                    .transaction_snapshot_identity(),
            };
            frame.row_changes.push(change);
            self.follow_row_change(&mut stack, &change)
        } else {
            drop(stack);
            let publication = self
                .row_locks
                .begin_change_publication(&self.runtime.cancellation)?;
            let result = self
                .row_locks
                .publish_row_changes(self.session_id, [pending]);
            drop(publication);
            result
        }
    }

    pub(crate) fn row_lock_manager(&self) -> std::sync::Arc<crate::row_locks::RowLockManager> {
        std::sync::Arc::clone(&self.row_locks)
    }

    /// Mark one in-flight SQL statement so every locking scope it executes, including scopes inside query-bearing commands, prepared execution, `EXPLAIN ANALYZE`, and DML sources, shares one row-lock recheck context. Host-callback statements nested inside another statement push their own frame.
    pub(crate) fn begin_row_lock_statement(&self) -> RowLockStatementScope<'_> {
        self.session.row_lock_statements.lock().push(None);
        RowLockStatementScope { engine: self }
    }

    /// The active statement's shared row-lock recheck context, created on first use with the statement snapshot's change epoch as its recheck baseline. A direct engine call outside any SQL statement owns an ephemeral context with the same baseline semantics.
    pub(crate) fn statement_row_lock_cache(
        &self,
    ) -> Result<std::sync::Arc<uqa_execution::row_locks::retry_cache::RowLockRetryCache>, SQLError>
    {
        let budget_bytes = self.work_mem_bytes()?;
        let baseline = self.row_lock_snapshot_change_baseline()?;
        let mut statements = self.session.row_lock_statements.lock();
        let Some(slot) = statements.last_mut() else {
            drop(statements);
            return Ok(std::sync::Arc::new(
                uqa_execution::row_locks::retry_cache::RowLockRetryCache::new(
                    budget_bytes,
                    self.row_lock_manager(),
                    baseline,
                ),
            ));
        };
        if let Some(cache) = slot.as_ref() {
            return Ok(std::sync::Arc::clone(cache));
        }
        let cache = std::sync::Arc::new(
            uqa_execution::row_locks::retry_cache::RowLockRetryCache::new(
                budget_bytes,
                self.row_lock_manager(),
                baseline,
            ),
        );
        *slot = Some(std::sync::Arc::clone(&cache));
        Ok(cache)
    }

    pub(crate) fn row_lock_snapshot_change_baseline(
        &self,
    ) -> Result<crate::row_locks::RowChangeBaseline, SQLError> {
        if let Some(frame) = self.session.transactions.lock().first() {
            return Ok(frame.snapshot_baseline.row_changes.clone());
        }
        self.row_locks
            .begin_change_snapshot(&self.runtime.cancellation)?
            .baseline()
    }

    pub(crate) fn update_statement_row_lock_baseline(
        &self,
        baseline: crate::row_locks::RowChangeBaseline,
    ) {
        if let Some(Some(cache)) = self.session.row_lock_statements.lock().last() {
            cache.set_snapshot_baseline(baseline);
        }
    }

    pub(crate) fn rollback_row_lock_acquisition(
        &self,
        acquisition: crate::row_locks::RowLockAcquisition,
    ) {
        self.row_locks.rollback_acquisition(acquisition);
    }
}

/// RAII frame for one in-flight SQL statement's shared row-lock recheck context. Dropping the frame releases the statement's change observation so the lock manager can prune retained row-change versions.
pub(crate) struct RowLockStatementScope<'engine> {
    engine: &'engine Engine,
}

impl uqa_execution::statement::batch::context::RowLockStatementGuard for RowLockStatementScope<'_> {}

impl uqa_execution::statement::batch::context::BatchRowLocks for Engine {
    fn begin_row_lock_statement(
        &self,
    ) -> Box<dyn uqa_execution::statement::batch::context::RowLockStatementGuard + '_> {
        Box::new(Engine::begin_row_lock_statement(self))
    }
    fn statement_row_lock_cache(
        &self,
    ) -> Result<std::sync::Arc<uqa_execution::row_locks::retry_cache::RowLockRetryCache>, SQLError>
    {
        Engine::statement_row_lock_cache(self)
    }
}

impl Drop for RowLockStatementScope<'_> {
    fn drop(&mut self) {
        self.engine.session.row_lock_statements.lock().pop();
    }
}

impl uqa_execution::row_locks::retry_cache::CommittedRowSource for crate::Engine {
    fn get_committed_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<uqa_storage::StoredDocument>, uqa_sql::SQLError> {
        crate::Engine::get_committed_document(self, table, doc_id)
    }
}
