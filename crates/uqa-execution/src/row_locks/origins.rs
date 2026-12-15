//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Replication origins are held by a backend across transaction boundaries.
//! The same short catalog gate serializes claims and position publications.

use super::{RowLockManager, ScopedRelationLock};
use uqa_core::{CancellationToken, LogSequenceNumber};
use uqa_sql::{catalog::replication_origins::ReplicationOriginID, SQLError};
use uqa_storage::replication_log::Stamp;

#[derive(Debug, Clone, Copy)]
pub struct Attachment {
    pub id: ReplicationOriginID,
    pub stamp: Stamp,
}

impl Attachment {
    pub fn new(id: ReplicationOriginID) -> Self {
        Self {
            id,
            stamp: Stamp {
                remote: LogSequenceNumber(0),
                timestamp: 0,
            },
        }
    }
}

pub struct OriginGuard<'a> {
    pub(super) manager: &'a RowLockManager,
    pub(super) session: u64,
    _guard: ScopedRelationLock<'a>,
}

impl RowLockManager {
    pub fn origin_attachment(&self, session: u64) -> Option<Attachment> {
        self.state.lock().backends.get(&session)?.origin
    }

    pub fn lock_origins(
        &self,
        session: u64,
        cancel: &CancellationToken,
    ) -> Result<OriginGuard<'_>, SQLError> {
        Ok(OriginGuard {
            manager: self,
            session,
            _guard: self.origin_publication_lock(session, cancel)?,
        })
    }
}

impl OriginGuard<'_> {
    /// Release the publication lock so the owner can reset its session.
    /// Local detach wakes waiters. The regular wait interval also covers
    /// owners that exit or detach in another process.
    pub(crate) fn wait_for_release(self, cancel: &CancellationToken) -> Result<(), SQLError> {
        let manager = self.manager;
        drop(self);
        manager
            .wake
            .wait_for(&mut manager.state.lock(), super::WAIT_SLICE);
        cancel.check()?;
        Ok(())
    }

    pub fn attached(&self) -> Option<Attachment> {
        self.manager.origin_attachment(self.session)
    }

    pub fn owner(&self, id: ReplicationOriginID) -> Result<Option<i32>, SQLError> {
        if let Some(shared) = self.manager.coordinator()? {
            return shared
                .origin_owner(id.number().get())
                .map_err(SQLError::Internal);
        }
        Ok(self
            .manager
            .state
            .lock()
            .backends
            .values()
            .find_map(|backend| backend.origin.filter(|a| a.id == id).map(|_| backend.pid)))
    }

    pub fn attach(&self, value: Option<Attachment>) -> Result<(), SQLError> {
        let previous = self.attached();
        let selected = value.map(|a| a.id);
        if previous.map(|a| a.id) != selected {
            if let Some(shared) = self.manager.coordinator()? {
                shared
                    .select_origin(self.session, selected.map(|id| id.number().get()))
                    .map_err(SQLError::Internal)?;
            }
        }
        let mut state = self.manager.state.lock();
        let backend = state.backends.get_mut(&self.session).ok_or_else(|| {
            SQLError::Internal("replication origin backend is no longer registered".into())
        })?;
        backend.origin = value;
        if previous.is_some() && value.is_none() {
            self.manager.wake.notify_all();
        }
        Ok(())
    }
}
