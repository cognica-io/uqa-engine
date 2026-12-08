//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind native sequence values to actual Engine session and catalog guards.
use crate::{Engine, SessionLastSequenceReference, SessionSequenceValue, SessionState};
use std::collections::BTreeMap;
use uqa_core::RelationIdentity;
use uqa_execution::catalog::sequence::values::context::{
    SequenceCachesWrite, SequenceHistoryOperation, SequenceHistoryWrite, SequenceSessionRead,
    SequenceSessionWrite, SequenceStatesWrite, SequenceValueContext, SequenceValueOperation,
    SequenceValueRuntime, SequenceValueTransactions,
};
use uqa_sql::{catalog::sequence_functions::value_error::SequenceValueError, SQLError};
use uqa_storage::{PersistentStorageSession, StorageBackendResult};
struct SessionRead<'a>(parking_lot::RwLockReadGuard<'a, SessionState>);
struct SessionWrite<'a>(crate::state::SessionStateWriteGuard<'a>);
impl SequenceSessionRead for SessionRead<'_> {
    fn currvals(&self) -> &BTreeMap<RelationIdentity, SessionSequenceValue> {
        &self.0.sequence_currvals
    }
    fn last(&self) -> Option<&SessionLastSequenceReference> {
        self.0.last_sequence.as_ref()
    }
}
impl SequenceSessionWrite for SessionWrite<'_> {
    fn currvals_mut(&mut self) -> &mut BTreeMap<RelationIdentity, SessionSequenceValue> {
        &mut self.0.sequence_currvals
    }
    fn last_mut(&mut self) -> &mut Option<SessionLastSequenceReference> {
        &mut self.0.last_sequence
    }
}
impl SequenceValueRuntime for Engine {
    fn cancellation(&self) -> &uqa_core::CancellationToken {
        &self.runtime.cancellation
    }
    fn states_write(&self) -> SequenceStatesWrite<'_> {
        Box::new(self.durable.sequences.write())
    }
    fn caches(&self) -> SequenceCachesWrite<'_> {
        Box::new(self.session.sequence_caches.lock())
    }
    fn session_read(&self) -> Box<dyn SequenceSessionRead + '_> {
        Box::new(SessionRead(self.session.state.read()))
    }
    fn session_write(&self) -> Box<dyn SequenceSessionWrite + '_> {
        Box::new(SessionWrite(self.session.state.write()))
    }
    fn current_transaction_is_read_only(&self) -> bool {
        Engine::current_transaction_is_read_only(self)
    }
    fn require_sequence_value_durability(&self) -> StorageBackendResult<()> {
        self.storage.backend.as_ref().map_or(Ok(()), |backend| {
            backend.require_sequence_value_durability()
        })
    }
    fn open_nontransactional_sequence_session(
        &self,
    ) -> StorageBackendResult<Option<PersistentStorageSession>> {
        if self.versioned_backend_transactions() {
            return self
                .storage
                .backend
                .as_ref()
                .map(|backend| backend.open_sequence_value_session(&self.runtime.cancellation))
                .transpose();
        }
        Engine::open_independent_catalog_session(self, Some(&self.runtime.cancellation))
    }
    fn prepare_explicit_transaction_writer(&self) -> Result<(), SQLError> {
        self.prepare_transaction_writer().map(|_| ())
    }
    fn sequence_positions(&self) -> Option<&crate::row_locks::RowLockManager> {
        self.shared_sequence_positions()
            .map(|positions| &**positions)
    }
    fn with_sequence_histories(
        &self,
        operation: SequenceHistoryOperation<'_>,
    ) -> Result<Option<i64>, SequenceValueError> {
        let sources = self
            .session
            .transactions
            .lock()
            .iter()
            .map(|frame| frame.nontransactional_sequence_values.clone())
            .collect::<Vec<_>>();
        let mut guards = sources
            .iter()
            .map(|source| Box::new(source.write()) as SequenceHistoryWrite<'_>)
            .collect::<Vec<_>>();
        operation(&mut guards)
    }
}

impl SequenceValueTransactions for Engine {
    fn begin_value_write(&self) -> Result<(), SQLError> {
        self.select_transaction_undo()
    }

    fn with_value_transaction(
        &self,
        operation: SequenceValueOperation<'_>,
    ) -> Result<i64, SequenceValueError> {
        // SQL workers run inside the parent statement's admitted operation. Its owner receives their errors and unwinds only after execution joins them; a worker must neither reenter the statement gate nor roll back a transaction still used by its siblings. Direct value calls enter that same ownership boundary in with_sequence_value_session.
        if self.transaction_depth() != 0 {
            operation()
        } else {
            self.transaction_with_error(|_| operation(), SequenceValueError::from)
        }
    }

    fn transaction_lock_mark(&self) -> u32 {
        self.session
            .transactions
            .lock()
            .first()
            .map_or(0, |frame| frame.begin_lock_mark)
    }
}

impl Engine {
    /// The store of exact sequence positions. Independent sessions allocate the values of persistent sequences only over a versioned backend, whose durable sequence records then run ahead of the values handed out.
    pub(crate) fn shared_sequence_positions(
        &self,
    ) -> Option<&std::sync::Arc<crate::row_locks::RowLockManager>> {
        (self.versioned_backend_transactions() && self.storage.provider.is_some())
            .then_some(&self.row_locks)
    }

    pub(crate) fn sequence_value_context(&self) -> SequenceValueContext<'_> {
        SequenceValueContext {
            catalog: self.catalog_execution(),
            locks: self,
            transactions: self,
            snapshots: self,
            privileges: self.sequence_privilege_inquiry(),
            runtime: self,
            storage: self.storage.catalog.as_deref(),
        }
    }

    fn with_sequence_value_session(
        &self,
        operation: impl FnOnce(SequenceValueContext<'_>) -> Result<i64, SequenceValueError>,
    ) -> Result<i64, String> {
        let _statement = self.lock_statement_gate();
        let outside_statement = self
            .runtime
            .sql_execution_depth
            .load(std::sync::atomic::Ordering::Relaxed)
            == 0
            && self.session.row_lock_statements.lock().is_empty();
        let run = |engine: &Self| {
            let _snapshot = if outside_statement {
                engine.prepare_explicit_statement_snapshot(true)?
            } else {
                None
            };
            operation(engine.sequence_value_context())
        };
        let result = if self.transaction_depth() != 0 {
            self.run_existing_transaction_operation(|| run(self), SequenceValueError::from)
        } else {
            self.transaction_with_error(run, SequenceValueError::from)
        };
        result.map_err(|error| error.to_string())
    }

    pub fn nextval(&self, name: &str) -> Result<i64, String> {
        self.with_sequence_value_session(|values| values.nextval(name))
    }
    pub(crate) fn nextval_sql(&self, name: &str) -> Result<i64, SQLError> {
        self.sequence_value_context()
            .nextval(name)
            .map_err(SequenceValueError::into_sql_error)
    }
    pub fn currval(&self, name: &str) -> Result<i64, String> {
        self.with_sequence_value_session(|values| values.currval(name))
    }
    pub(crate) fn currval_sql(&self, name: &str) -> Result<i64, SQLError> {
        self.sequence_value_context()
            .currval(name)
            .map_err(SequenceValueError::into_sql_error)
    }
    pub fn lastval(&self) -> Result<i64, String> {
        self.with_sequence_value_session(|values| values.lastval())
    }
    pub(crate) fn lastval_sql(&self) -> Result<i64, SQLError> {
        self.sequence_value_context()
            .lastval()
            .map_err(SequenceValueError::into_sql_error)
    }
    pub fn setval(&self, name: &str, value: i64) -> Result<i64, String> {
        self.setval_with_is_called(name, value, true)
    }
    pub fn setval_with_is_called(
        &self,
        name: &str,
        value: i64,
        is_called: bool,
    ) -> Result<i64, String> {
        self.with_sequence_value_session(|values| values.setval(name, value, is_called))
    }
    pub(crate) fn setval_sql(
        &self,
        name: &str,
        value: i64,
        is_called: bool,
    ) -> Result<i64, SQLError> {
        self.sequence_value_context()
            .setval(name, value, is_called)
            .map_err(SequenceValueError::into_sql_error)
    }
}
