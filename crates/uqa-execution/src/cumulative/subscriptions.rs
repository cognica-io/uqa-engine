//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-wide subscriber statistics and worker registrations. Pending
//! catalog edits are reconciled with the final transaction image. A worker
//! handle belongs to the session whose backend PID it reports.

use super::{DatabaseStatistics, StatisticsView};
use std::{collections::HashMap, num::NonZeroU32, sync::Arc};
use uqa_core::LogSequenceNumber;
use uqa_sql::{
    catalog::subscriptions::{StoredSubscription, SubscriptionRelationState},
    SQLError,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionWorkerKind {
    Apply,
    ParallelApply { leader_pid: i32 },
    TableSynchronization { relation: NonZeroU32 },
}

impl SubscriptionWorkerKind {
    pub(crate) fn allowed(self, subscription: &StoredSubscription) -> bool {
        match self {
            Self::Apply | Self::ParallelApply { .. } => true,
            Self::TableSynchronization { relation } => {
                subscription.relation_index(relation).is_some_and(|index| {
                    !matches!(
                        subscription.relations[index].state(),
                        SubscriptionRelationState::Synchronized | SubscriptionRelationState::Ready
                    )
                })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionProgress {
    pub received_lsn: Option<LogSequenceNumber>,
    pub last_msg_send_time: Option<i64>,
    pub last_msg_receipt_time: Option<i64>,
    pub latest_end_lsn: Option<LogSequenceNumber>,
    pub latest_end_time: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionConflict {
    InsertExists,
    UpdateOriginDiffers,
    UpdateExists,
    UpdateMissing,
    DeleteOriginDiffers,
    DeleteMissing,
    MultipleUniqueConflicts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionEvent {
    Conflict(SubscriptionConflict),
    ApplyError(Option<SubscriptionConflict>),
    SyncError,
}

impl SubscriptionEvent {
    pub(crate) fn terminates_worker(self) -> bool {
        matches!(self, Self::ApplyError(_) | Self::SyncError)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub apply_errors: i64,
    pub sync_errors: i64,
    pub insert_exists: i64,
    pub update_origin_differs: i64,
    pub update_exists: i64,
    pub update_missing: i64,
    pub delete_origin_differs: i64,
    pub delete_missing: i64,
    pub multiple_unique_conflicts: i64,
    pub reset: Option<i64>,
}

impl Counts {
    fn record(&mut self, event: SubscriptionEvent) {
        use SubscriptionConflict as Conflict;
        let conflict = match event {
            SubscriptionEvent::ApplyError(conflict) => {
                self.apply_errors = self.apply_errors.saturating_add(1);
                conflict
            }
            SubscriptionEvent::SyncError => {
                self.sync_errors = self.sync_errors.saturating_add(1);
                None
            }
            SubscriptionEvent::Conflict(conflict) => Some(conflict),
        };
        if let Some(conflict) = conflict {
            let field = match conflict {
                Conflict::InsertExists => &mut self.insert_exists,
                Conflict::UpdateOriginDiffers => &mut self.update_origin_differs,
                Conflict::UpdateExists => &mut self.update_exists,
                Conflict::UpdateMissing => &mut self.update_missing,
                Conflict::DeleteOriginDiffers => &mut self.delete_origin_differs,
                Conflict::DeleteMissing => &mut self.delete_missing,
                Conflict::MultipleUniqueConflicts => &mut self.multiple_unique_conflicts,
            };
            *field = field.saturating_add(1);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Worker {
    pub subscription: NonZeroU32,
    pub pid: i32,
    pub kind: SubscriptionWorkerKind,
    pub progress: SubscriptionProgress,
}

#[derive(Default)]
pub(super) struct Registry {
    pub(super) counters: HashMap<u32, Counts>,
    workers: Vec<(Arc<()>, Worker)>,
}

impl Registry {
    pub(super) fn reconcile(&mut self, subscription: u32, row: Option<&StoredSubscription>) {
        if row.is_none() {
            self.counters.remove(&subscription);
        }
        self.workers.retain(|(_, w)| {
            if w.subscription.get() != subscription {
                return true;
            }
            row.is_some_and(|s| s.enabled && w.kind.allowed(s))
        });
    }

    fn remove(&mut self, registration: &Arc<()>) {
        let Some(index) = self
            .workers
            .iter()
            .position(|(id, _)| Arc::ptr_eq(id, registration))
        else {
            return;
        };
        let (_, worker) = self.workers.remove(index);
        if worker.kind == SubscriptionWorkerKind::Apply {
            self.workers.retain(|(_, w)| {
                !matches!(w.kind,
                SubscriptionWorkerKind::ParallelApply { leader_pid } if leader_pid == worker.pid)
            });
        }
    }
}

fn unavailable(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "55000".into(),
        message: message.into(),
    }
}

pub struct WorkerLease<'a> {
    database: &'a DatabaseStatistics,
    registration: Arc<()>,
    subscription: NonZeroU32,
}

impl Drop for WorkerLease<'_> {
    fn drop(&mut self) {
        self.database
            .subscriptions
            .lock()
            .remove(&self.registration);
    }
}

impl WorkerLease<'_> {
    pub(crate) fn subscription(&self) -> NonZeroU32 {
        self.subscription
    }

    pub fn progress(&self, progress: SubscriptionProgress) -> Result<(), SQLError> {
        let mut registry = self.database.subscriptions.lock();
        let (_, worker) = registry
            .workers
            .iter_mut()
            .find(|(id, _)| Arc::ptr_eq(&self.registration, id))
            .ok_or_else(|| unavailable("subscription worker is no longer active"))?;
        worker.progress = progress;
        Ok(())
    }

    pub(crate) fn report(&self, event: SubscriptionEvent) -> Result<(), SQLError> {
        let mut registry = self.database.subscriptions.lock();
        let (_, worker) = registry
            .workers
            .iter()
            .find(|(id, _)| Arc::ptr_eq(&self.registration, id))
            .ok_or_else(|| unavailable("subscription worker is no longer active"))?;
        let syncing = matches!(
            worker.kind,
            SubscriptionWorkerKind::TableSynchronization { .. }
        );
        if event.terminates_worker() && syncing != matches!(event, SubscriptionEvent::SyncError) {
            return Err(unavailable("event does not match subscription worker type"));
        }
        registry
            .counters
            .entry(self.subscription.get())
            .or_default()
            .record(event);
        if event.terminates_worker() {
            registry.remove(&self.registration);
        }
        Ok(())
    }
}

impl DatabaseStatistics {
    pub(crate) fn register_worker(
        &self,
        subscription: NonZeroU32,
        pid: i32,
        kind: SubscriptionWorkerKind,
    ) -> Result<WorkerLease<'_>, SQLError> {
        use SubscriptionWorkerKind as Kind;
        let mut registry = self.subscriptions.lock();
        if registry.workers.iter().any(|(_, active)| {
            active.pid == pid
                || (active.subscription == subscription
                    && active.kind == kind
                    && !matches!(kind, Kind::ParallelApply { .. }))
        }) {
            return Err(unavailable("subscription worker is already active"));
        }
        if let Kind::ParallelApply { leader_pid } = kind {
            if !registry.workers.iter().any(|(_, active)| {
                active.pid == leader_pid
                    && active.subscription == subscription
                    && active.kind == Kind::Apply
            }) {
                return Err(unavailable("subscription apply leader is not active"));
            }
        }
        let registration = Arc::new(());
        registry.workers.push((
            registration.clone(),
            Worker {
                subscription,
                pid,
                kind,
                progress: SubscriptionProgress::default(),
            },
        ));
        Ok(WorkerLease {
            database: self,
            registration,
            subscription,
        })
    }
}

impl StatisticsView<'_> {
    pub(crate) fn subscription_changed(self, oid: u32) {
        self.session
            .pending
            .lock()
            .changed_subscriptions
            .insert(oid);
    }

    pub(crate) fn subscription(self, oid: u32) -> Counts {
        self.read(
            || {
                self.database
                    .subscriptions
                    .lock()
                    .counters
                    .get(&oid)
                    .copied()
                    .unwrap_or_default()
            },
            |cache, read| *cache.subscriptions.entry(oid).or_insert_with(read),
            |snapshot| {
                snapshot
                    .subscriptions
                    .get(&oid)
                    .copied()
                    .unwrap_or_default()
            },
        )
    }

    pub(crate) fn reset_subscriptions(self, subscriptions: impl Iterator<Item = u32>) {
        let mut registry = self.database.subscriptions.lock();
        let reset = Some(uqa_core::clock_timestamp_micros());
        for oid in subscriptions {
            registry.counters.insert(
                oid,
                Counts {
                    reset,
                    ..Counts::default()
                },
            );
        }
    }

    pub(crate) fn workers(self, subscription: Option<NonZeroU32>) -> Vec<Worker> {
        let registry = self.database.subscriptions.lock();
        let mut workers = registry.workers.iter().map(|(_, worker)| *worker);
        match subscription {
            Some(id) => workers
                .find(|worker| worker.subscription == id)
                .into_iter()
                .collect(),
            None => workers.collect(),
        }
    }
}
