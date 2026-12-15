//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL backend identity for lock holders and waiters in a database.

use super::activity_publication::{BackendActivityPublisher, BackendIdentity};
use super::RowLockManager;
use crate::catalog::activity::{BackendActivity, BackendActivitySource};
use std::sync::{Arc, Weak};
use uqa_sql::catalog::wait_events::BackendWait;
use uqa_sql::SQLError;

pub(crate) struct BackendActivityRecord {
    pub(crate) pid: i32,
    pub(crate) activity: BackendActivity,
    source: ActivitySource,
}

enum ActivitySource {
    Local(Weak<dyn BackendActivitySource>),
    Remote(BackendIdentity),
}

impl BackendActivityRecord {
    pub(crate) fn wait_event(
        &self,
        manager: &RowLockManager,
        lock_wait: Option<BackendWait>,
    ) -> Result<Option<BackendWait>, SQLError> {
        match &self.source {
            ActivitySource::Local(source) => Ok(source
                .upgrade()
                .and_then(|live| live.wait_event().or(lock_wait))),
            ActivitySource::Remote(key) => manager
                .coordinator()?
                .expect("remote backend coordinator")
                .remote_backend_wait(*key, lock_wait)
                .map_err(SQLError::Internal),
        }
    }
}

pub(crate) type BackendActivityRows = Arc<[BackendActivityRecord]>;

pub(crate) struct DatabaseBackends(BackendActivityRows);

impl DatabaseBackends {
    pub(crate) fn count(&self, oid: u32) -> usize {
        self.0
            .iter()
            .filter(|record| {
                let database = record.activity.status.connection.database();
                database.map_or(0, |(id, _)| id) == i64::from(oid)
            })
            .count()
    }
}

impl RowLockManager {
    /// Bind the lock manager's session number to the SQL backend PID assigned by the database.
    pub fn allocate_backend_session(&self, process_id: i32) -> Result<u64, SQLError> {
        self.register_backend(process_id, false)
            .map(|(session, _)| session)
    }

    pub fn register_backend_activity<T: BackendActivitySource + 'static>(
        &self,
        process_id: i32,
        source: &Arc<T>,
    ) -> Result<u64, SQLError> {
        let (session, publication) = self.register_backend(process_id, true)?;
        let bound = source
            .bind_publication(publication.clone())
            .and_then(|()| publication.as_ref().map_or(Ok(()), |p| p.check()));
        if let Err(error) = bound {
            self.unregister_backend_session(session)?;
            return Err(error);
        }
        let weak: Weak<T> = Arc::downgrade(source);
        self.state
            .lock()
            .backends
            .get_mut(&session)
            .expect("new backend")
            .activity = Some(weak);
        Ok(session)
    }

    fn register_backend(
        &self,
        process_id: i32,
        publish_activity: bool,
    ) -> Result<(u64, Option<Arc<BackendActivityPublisher>>), SQLError> {
        let session = self.allocate_session();
        let number = if let Some(coordinator) = self.coordinator()? {
            coordinator
                .register_backend(session, process_id)
                .map_err(SQLError::Internal)?
        } else {
            u32::try_from(session)
                .map_err(|_| SQLError::Internal("backend number exhausted".into()))?
        };
        let mut backend = super::transaction_locks::BackendLocks::new(process_id, number);
        let publication = match (&self.cross, publish_activity) {
            (Some(super::CrossAttachment::Active(coordinator)), true) => Some(Arc::new(
                BackendActivityPublisher::new(Arc::clone(coordinator), session, number),
            )),
            _ => None,
        };
        backend.snapshots = super::snapshots::BackendSnapshots::new(publication.clone());
        self.state.lock().backends.insert(session, backend);
        Ok((session, publication))
    }

    fn virtual_transaction(&self, session: Option<u64>) -> Option<Arc<super::VirtualTransaction>> {
        self.state.lock().backends.get(&session?)?.active.upgrade()
    }

    pub(crate) fn backend_activity(
        &self,
        observer: Option<u64>,
    ) -> Result<BackendActivityRows, SQLError> {
        let Some(transaction) = self.virtual_transaction(observer) else {
            return self.capture_backend_activity();
        };
        let mut snapshot = transaction.activity_snapshot.lock();
        if let Some(rows) = snapshot.as_ref() {
            return Ok(Arc::clone(rows));
        }
        let rows = self.capture_backend_activity()?;
        *snapshot = Some(Arc::clone(&rows));
        Ok(rows)
    }

    pub(crate) fn clear_activity_snapshot(&self, observer: Option<u64>) {
        if let Some(transaction) = self.virtual_transaction(observer) {
            *transaction.activity_snapshot.lock() = None;
        }
    }

    pub(crate) fn database_backends(
        &self,
        observer: Option<u64>,
    ) -> Result<DatabaseBackends, SQLError> {
        self.backend_activity(observer).map(DatabaseBackends)
    }

    fn capture_backend_activity(&self) -> Result<BackendActivityRows, SQLError> {
        self.finish_retirements()?;
        let backends: Vec<_> = self
            .state
            .lock()
            .backends
            .values()
            .filter_map(|backend| {
                Some((
                    backend.number,
                    backend.pid,
                    backend.top_level_xid(),
                    backend.snapshots.xmin(),
                    backend.snapshots.publication().cloned(),
                    backend.activity.as_ref()?.clone(),
                ))
            })
            .collect();
        // Session state may itself require the lock manager. Release the registry before reading it.
        let mut records = Vec::with_capacity(backends.len());
        for (number, pid, xid, xmin, publication, source) in backends {
            if let Some(publication) = publication {
                publication.check()?;
            }
            if let Some(activity) = source.upgrade().and_then(|live| live.activity(xid, xmin)) {
                records.push((
                    number,
                    BackendActivityRecord {
                        pid,
                        activity,
                        source: ActivitySource::Local(source),
                    },
                ));
            }
        }
        if let Some(coordinator) = self.coordinator()? {
            for (key, pid, activity) in coordinator
                .remote_backend_activity()
                .map_err(SQLError::Internal)?
            {
                records.push((
                    key.number,
                    BackendActivityRecord {
                        pid,
                        activity,
                        source: ActivitySource::Remote(key),
                    },
                ));
            }
        }
        records.sort_unstable_by_key(|(number, _)| *number);
        Ok(records.into_iter().map(|(_, record)| record).collect())
    }

    /// Retire a backend after its locks have been released. Transaction end keeps its PID registered.
    pub fn unregister_backend_session(&self, session: u64) -> Result<(), SQLError> {
        self.forget_backend(session);
        if let Some(coordinator) = self.coordinator()? {
            coordinator
                .unregister_backend(session)
                .map_err(SQLError::Internal)?;
        }
        Ok(())
    }

    fn forget_backend(&self, session: u64) {
        let backend = self.state.lock().backends.remove(&session);
        if let Some(publication) = backend.as_ref().and_then(|b| b.snapshots.publication()) {
            publication.retire();
        }
    }

    pub fn blocking_pids(&self, process_id: i32) -> Result<Vec<i32>, SQLError> {
        let mut pids = if let Some(coordinator) = self.coordinator()? {
            let _snapshot = self.prepared_admission()?;
            let mut active = coordinator
                .blocking_backend_pids(process_id)
                .map_err(SQLError::Internal)?;
            if self.has_prepared_owners()
                && self.observed_locks()?.iter().any(|lock| {
                    lock.pid == process_id
                        && lock.wait_started.is_some()
                        && self.prepared_blocks(lock)
                })
            {
                active.push(super::prepared::BLOCKER_PID);
            }
            active
        } else {
            let state = self.state.lock();
            let Some(session) = state
                .backends
                .iter()
                .find_map(|(&session, backend)| (backend.pid == process_id).then_some(session))
            else {
                return Ok(Vec::new());
            };
            let pending = state.backends[&session]
                .wait
                .and_then(|(target, _)| match target {
                    super::TransactionLockId::Assigned(xid) if self.prepared_holds_xid(xid) => {
                        Some(super::prepared::BLOCKER_PID)
                    }
                    _ => None,
                });
            state
                .blocking_sessions(session)
                .filter_map(|blocker| {
                    state
                        .backends
                        .get(&blocker)
                        .map(|b| b.pid)
                        .or_else(|| self.prepared_blocker(blocker))
                })
                .chain(pending)
                .collect()
        };
        pids.sort_unstable();
        pids.dedup();
        Ok(pids)
    }
}
