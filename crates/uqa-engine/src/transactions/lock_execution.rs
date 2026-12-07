//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind execution lock requests to the active engine transaction.

use crate::Engine;
use std::sync::Arc;
use uqa_core::DocId;
use uqa_execution::row_locks::{
    session::RowLockSession, LockAcquire, PhysicalRowChangeTarget, RowChangeTarget, RowLockManager,
};
use uqa_sql::{
    ast::{LockStrength, LockWait},
    SQLError,
};

impl Engine {
    fn mark_selected_tuple(
        &self,
        table: &str,
        key: uqa_execution::row_locks::RowLockKey,
        strength: LockStrength,
    ) -> Result<(), SQLError> {
        use uqa_execution::row_locks::tuple_headers::locker_status;
        use uqa_storage::mvcc::MultiXactMember;

        let doc_id = key.doc_id;
        let Some(state) = self.query_table_for_read(table)? else {
            return Ok(());
        };
        let own_write = self.row_changed_in_open_transaction(table, doc_id)?;
        let header = if own_write {
            self.raw_command_visible_metadata(table, &state, doc_id)?
        } else {
            match self.committed_row_successor(table, doc_id)? {
                RowChangeTarget::Deleted => None,
                RowChangeTarget::Present(id) if id != doc_id => None,
                RowChangeTarget::Present(_) if self.current_transaction_uses_fixed_snapshot() => {
                    None
                }
                RowChangeTarget::Present(_) => {
                    self.committed_document_metadata(table, &state, doc_id)?
                }
                RowChangeTarget::Unchanged => {
                    match self.raw_command_visible_metadata(table, &state, doc_id)? {
                        Some(header) => Some(header),
                        None => self.committed_document_metadata(table, &state, doc_id)?,
                    }
                }
            }
        };
        if let Some(header) = header {
            let xid = self
                .row_locks
                .granted_row_xid(self.session_id, key, strength)
                .ok_or_else(|| {
                    SQLError::Internal("physical row lock requires an active transaction".into())
                })?;
            self.change_document_header(
                table,
                &state,
                doc_id,
                header,
                MultiXactMember {
                    xid,
                    status: locker_status(strength),
                },
                uqa_execution::row_locks::tuple_headers::TupleHeaderOperation::Lock,
            )?;
        }
        Ok(())
    }
}

impl RowLockSession for Engine {
    fn lock_manager(&self) -> Arc<RowLockManager> {
        self.row_lock_manager()
    }
    fn lock_row(
        &self,
        table: &str,
        doc_id: DocId,
        strength: LockStrength,
        wait: LockWait,
        display_name: &str,
    ) -> Result<LockAcquire, SQLError> {
        Engine::lock_row(self, table, doc_id, strength, wait, display_name)
    }
    fn lock_tuple(
        &self,
        table: &str,
        doc_id: DocId,
        strength: LockStrength,
        wait: LockWait,
        display_name: &str,
    ) -> Result<LockAcquire, SQLError> {
        let (key, outcome) = self.acquire_row_lock(table, doc_id, strength, wait, display_name)?;
        if let LockAcquire::Granted { acquisition, .. } = outcome {
            if let Err(error) = self.mark_selected_tuple(table, key, strength) {
                if let Some(acquisition) = acquisition {
                    self.row_locks.rollback_acquisition(acquisition);
                }
                return Err(error);
            }
        }
        Ok(outcome)
    }
    fn uses_fixed_snapshot(&self) -> bool {
        self.current_transaction_uses_fixed_snapshot()
    }
    fn committed_row_successor(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<RowChangeTarget, SQLError> {
        Engine::committed_row_successor(self, table, doc_id)
    }
    fn committed_physical_row_successor(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<PhysicalRowChangeTarget, SQLError> {
        Engine::committed_physical_row_successor(self, table, doc_id)
    }
    fn table_for_lock_hash(&self, table_hash: u64) -> Result<String, SQLError> {
        self.row_lock_table_for_hash(table_hash)
    }
}
