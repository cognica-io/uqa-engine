//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A process-independent directory of prepared lock owners. A transfer is
//! serialized with grant admission. The final outcome releases ownership
//! through the same database commit which consumes the journal entry.

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
use super::super::cross_process::prepared::Lease;
use super::{Participant, Reader, RecoveredTransactionIDs, RowLockManager, SQLError};
use parking_lot::{Mutex, MutexGuard};
use std::sync::{Arc, OnceLock};

#[derive(Default)]
pub(super) struct Access {
    changes: Mutex<()>,
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    revision: Mutex<Option<i64>>,
    source: OnceLock<Reader>,
}

pub(super) struct Transition<'a> {
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    _lease: Option<Lease<'a>>,
    _changes: MutexGuard<'a, ()>,
}

pub(in crate::row_locks) struct Admission<'a> {
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    lease: Option<Lease<'a>>,
    revision: Option<MutexGuard<'a, Option<i64>>>,
}

impl Admission<'_> {
    fn revision(&self) -> Result<Option<i64>, SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = &self.lease {
            return native.revision();
        }
        Ok(None)
    }

    pub(super) fn invalidate(&self, resolving: bool) -> Result<(), SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = &self.lease {
            return native.invalidate(resolving);
        }
        let _ = resolving;
        Ok(())
    }
}

impl Access {
    pub(super) fn start(&self, locks: &RowLockManager, proposed: usize) -> Result<usize, SQLError> {
        if let Some(limit) = locks.prepared_capacity() {
            return Ok(limit);
        }
        let _start = self.changes.lock();
        if let Some(limit) = locks.prepared_capacity() {
            return Ok(limit);
        }
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        let proposed = match locks.coordinator()? {
            Some(native) => native.prepared_limit(proposed)?,
            None => proposed,
        };
        Ok(*locks.prepared.capacity.get_or_init(|| proposed))
    }

    pub(super) fn transition<'a>(
        &'a self,
        locks: &'a RowLockManager,
    ) -> Result<Transition<'a>, SQLError> {
        let changes = self.changes.lock();
        let _ = locks;
        Ok(Transition {
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            _lease: locks
                .coordinator()?
                .map(super::super::FileLockCoordinator::prepared_transition)
                .transpose()?,
            _changes: changes,
        })
    }

    pub(super) fn enter<'a>(
        &'a self,
        locks: &'a RowLockManager,
    ) -> Result<Admission<'a>, SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if locks.prepared_capacity().is_some_and(|limit| limit > 0) {
            if let Some(native) = locks.coordinator()? {
                let revision = self.revision.lock();
                return Ok(Admission {
                    lease: Some(native.prepared_admission()?),
                    revision: Some(revision),
                });
            }
        }
        let _ = locks;
        Ok(Admission {
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            lease: None,
            revision: None,
        })
    }

    pub(super) fn recover(
        &self,
        locks: &RowLockManager,
        recover_ids: impl FnOnce() -> Result<RecoveredTransactionIDs, SQLError>,
        read: impl FnOnce() -> Result<Vec<Arc<Participant>>, SQLError>,
        open: impl FnOnce() -> Result<Reader, SQLError>,
    ) -> Result<(), SQLError> {
        if locks.prepared.recovered.get().is_some() {
            return Ok(());
        }
        let _change = self.changes.lock();
        if locks.prepared.recovered.get().is_some() {
            return Ok(());
        }
        let creators = recover_ids()?;
        let mut admission = self.enter(locks)?;
        if admission.revision.is_some() {
            let source = open()?;
            locks.restore_directory(source()?, creators)?;
            let version = admission.revision()?;
            if let Some(cache) = admission.revision.as_deref_mut() {
                *cache = version;
            }
            let _ = self.source.set(source);
        } else {
            locks.restore_directory(read()?, creators)?;
        }
        let _ = locks.prepared.recovered.set(());
        Ok(())
    }
}

impl RowLockManager {
    /// Keep the lease through each individual grant attempt, releasing it
    /// before waiting. A process may disappear on either side of PREPARE.
    pub(in crate::row_locks) fn prepared_admission(&self) -> Result<Admission<'_>, SQLError> {
        let access = &self.prepared.access;
        let mut admission = access.enter(self)?;
        if let Some(source) = access.source.get() {
            let revision = admission.revision()?;
            if let Some(cache) = admission.revision.as_deref_mut() {
                if revision.is_none() || *cache != revision {
                    self.restore_directory(source()?, RecoveredTransactionIDs::default())?;
                    *cache = revision;
                }
            }
        }
        Ok(admission)
    }
}
