//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scoped row-change snapshot and publication gates.

use super::{
    change_gate_claim, ByteClaim, CrossAttachment, Duration, Instant, RowChangeBaseline,
    RowLockManager, RwLockReadGuard, RwLockWriteGuard, SQLError, CHANGE_GATE_SESSION,
    CHANGE_GATE_WAIT_LIMIT, WAIT_SLICE,
};

pub struct RowChangeSnapshot<'manager> {
    manager: &'manager RowLockManager,
    cross_claim: Option<ByteClaim>,
    _local: RwLockReadGuard<'manager, ()>,
}

/// Serializes writers' final preparation without preventing readers from pinning committed snapshots.
pub struct RowChangePreparation<'manager> {
    manager: &'manager RowLockManager,
    cross_claim: Option<ByteClaim>,
    _local: RwLockWriteGuard<'manager, ()>,
}

pub struct RowChangePublication<'manager> {
    manager: &'manager RowLockManager,
    cross_claim: Option<ByteClaim>,
    _local: RwLockWriteGuard<'manager, ()>,
}

impl RowChangeSnapshot<'_> {
    /// Capture an SQL data view's XID horizon while commits are still excluded by its snapshot gate.
    pub fn transaction_baseline(
        &self,
        protect: bool,
    ) -> Result<super::TransactionSnapshotBaseline, SQLError> {
        Ok(super::TransactionSnapshotBaseline {
            row_changes: self.baseline()?,
            snapshot: self.manager.sample_transaction_snapshot(protect)?,
        })
    }

    /// Snapshot writers after pinning the physical heap and visible rows while commits are excluded.
    pub fn running_transactions(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<uqa_core::memory::BudgetedHashSet<u32>> {
        control.check()?;
        let _snapshot = self.manager.prepared_admission().map_err(|error| {
            crate::storage_errors::catalog_read_error("capture prepared transactions", error)
        })?;
        let mut running = uqa_core::memory::BudgetedHashSet::new(control.memory());
        if let Some(coordinator) = self.manager.coordinator().map_err(|error| {
            crate::storage_errors::catalog_read_error("capture running transactions", error)
        })? {
            coordinator.collect_running_xids(control, &mut running)?;
        } else {
            let state = self.manager.state.lock();
            for xid in state
                .backends
                .values()
                .flat_map(super::transaction_locks::BackendLocks::running_xids)
            {
                control.check()?;
                running.insert(xid)?;
            }
        }
        self.manager
            .with_prepared_xids(|pending| -> uqa_storage::StorageBackendResult<()> {
                for xid in pending {
                    control.check()?;
                    running.insert(xid)?;
                }
                Ok(())
            })?;
        Ok(running)
    }

    pub fn heap_removal_horizon(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<super::HeapRemovalHorizon> {
        self.manager.heap_removal_horizon(control)
    }

    pub fn baseline(&self) -> Result<RowChangeBaseline, SQLError> {
        let epoch = self.manager.current_change_epoch();
        let (cross_sequence, retention) = match self.manager.cross.as_ref() {
            Some(CrossAttachment::Active(coordinator)) => {
                let (sequence, lease) = coordinator
                    .pin_change_sequence()
                    .map_err(SQLError::Internal)?;
                (sequence, Some(lease))
            }
            _ => (0, None),
        };
        Ok(RowChangeBaseline {
            epoch,
            cross_sequence,
            _retention: retention,
            _manager: self.manager.baseline_owner.upgrade(),
        })
    }
}

impl Drop for RowChangeSnapshot<'_> {
    fn drop(&mut self) {
        if let (Some(CrossAttachment::Active(coordinator)), Some(claim)) =
            (self.manager.cross.as_ref(), self.cross_claim)
        {
            coordinator.release(CHANGE_GATE_SESSION, &[claim]);
        }
    }
}

impl Drop for RowChangePreparation<'_> {
    fn drop(&mut self) {
        if let (Some(CrossAttachment::Active(coordinator)), Some(claim)) =
            (self.manager.cross.as_ref(), self.cross_claim)
        {
            coordinator.release(CHANGE_GATE_SESSION, &[claim]);
        }
    }
}

impl Drop for RowChangePublication<'_> {
    fn drop(&mut self) {
        if let (Some(CrossAttachment::Active(coordinator)), Some(claim)) =
            (self.manager.cross.as_ref(), self.cross_claim)
        {
            coordinator.release(CHANGE_GATE_SESSION, &[claim]);
        }
    }
}

impl RowLockManager {
    fn acquire_change_gate_claim(
        &self,
        claim: ByteClaim,
        cancel: &uqa_core::CancellationToken,
        deadline: Instant,
    ) -> Result<Option<ByteClaim>, SQLError> {
        let Some(CrossAttachment::Active(coordinator)) = self.cross.as_ref() else {
            return Ok(None);
        };
        loop {
            cancel.check()?;
            if let Ok(()) = coordinator
                .try_claim(CHANGE_GATE_SESSION, &[claim])
                .map_err(SQLError::Internal)?
            {
                return Ok(Some(claim));
            }
            if Instant::now() >= deadline {
                return Err(change_gate_timeout());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Serialize writer preparation through final publication. Snapshot readers do not acquire this guard. Acquire it before the snapshot/publication gate and release it after metadata publication.
    pub fn begin_change_preparation(
        &self,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<RowChangePreparation<'_>, SQLError> {
        let deadline = Instant::now() + CHANGE_GATE_WAIT_LIMIT;
        let local = loop {
            cancel.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(change_gate_timeout());
            }
            if let Some(local) = self
                .change_preparation
                .try_write_for(remaining.min(WAIT_SLICE))
            {
                break local;
            }
        };
        let cross_claim = self.acquire_change_gate_claim(
            super::cross_process::change_preparation_claim(),
            cancel,
            deadline,
        )?;
        Ok(RowChangePreparation {
            manager: self,
            cross_claim,
            _local: local,
        })
    }

    /// Hold the shared commit/snapshot gate while a storage snapshot is pinned and its row-change baseline is captured.
    pub fn begin_change_snapshot(
        &self,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<RowChangeSnapshot<'_>, SQLError> {
        let deadline = Instant::now() + CHANGE_GATE_WAIT_LIMIT;
        let local = loop {
            cancel.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(change_gate_timeout());
            }
            if let Some(local) = self.change_gate.try_read_for(remaining.min(WAIT_SLICE)) {
                break local;
            }
        };
        let cross_claim =
            self.acquire_change_gate_claim(change_gate_claim(false), cancel, deadline)?;
        Ok(RowChangeSnapshot {
            manager: self,
            cross_claim,
            _local: local,
        })
    }

    /// Hold the exclusive commit/snapshot gate from immediately before the backend commit through publication of its row-change metadata.
    pub fn begin_change_publication(
        &self,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<RowChangePublication<'_>, SQLError> {
        let deadline = Instant::now() + CHANGE_GATE_WAIT_LIMIT;
        let local = loop {
            cancel.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(change_gate_timeout());
            }
            if let Some(local) = self.change_gate.try_write_for(remaining.min(WAIT_SLICE)) {
                break local;
            }
        };
        let cross_claim =
            self.acquire_change_gate_claim(change_gate_claim(true), cancel, deadline)?;
        Ok(RowChangePublication {
            manager: self,
            cross_claim,
            _local: local,
        })
    }
}

pub(super) fn change_gate_timeout() -> SQLError {
    SQLError::Routine {
        sqlstate: "55P03".into(),
        message: format!(
            "timed out after {} seconds waiting for cross-process row-change coordination",
            CHANGE_GATE_WAIT_LIMIT.as_secs()
        ),
    }
}
