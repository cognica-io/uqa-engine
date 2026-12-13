//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admit and retire logical replication workers under the owning
//! subscription's lock. Only durable definition changes need a writer.

use super::{error, SubscriptionContext, SubscriptionRegistry};
use crate::cumulative::{
    subscriptions::{SubscriptionEvent, SubscriptionWorkerKind, WorkerLease},
    DatabaseStatistics,
};
use std::num::NonZeroU32;
use uqa_sql::{catalog::named_definitions::StoredDefinition, SQLError};

impl<R: SubscriptionRegistry> SubscriptionContext<'_, R> {
    pub fn start_worker<'db>(
        &self,
        database: &'db DatabaseStatistics,
        subscription: NonZeroU32,
        pid: i32,
        kind: SubscriptionWorkerKind,
    ) -> Result<WorkerLease<'db>, SQLError> {
        self.with_enabled(subscription, |_, row| {
            if !kind.allowed(row) {
                return Err(error(
                    "55000",
                    "subscription table is not awaiting synchronization",
                ));
            }
            database.register_worker(subscription, pid, kind)
        })
    }

    pub fn report_event(
        &self,
        worker: &WorkerLease<'_>,
        event: SubscriptionEvent,
    ) -> Result<(), SQLError> {
        self.with_enabled(worker.subscription(), |name, row| {
            worker.report(event)?;
            if row.disable_on_error && event.terminates_worker() {
                self.writer.prepare_writer()?;
                let resources = self.catalog.session.catalog_row_resources()?;
                let (mut next, _lease) = row.copy_definition(&resources.control())?.into_parts();
                next.enabled = false;
                self.change(Some(name), Some((name, next)))?;
            }
            Ok(())
        })
    }
}
