//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication of durable transaction changes after the backend commit.

use std::sync::atomic::Ordering;

use super::{Engine, SQLError, TransactionFrame};
use crate::notifications::NotificationCommitGuard;
use uqa_execution::row_locks::RowChangePublication;

impl Engine {
    pub(super) fn publish_committed_transaction_frame(
        &self,
        stack: &mut [TransactionFrame],
        mut committed: TransactionFrame,
        change_publication: Option<RowChangePublication<'_>>,
        notification_commit: Option<NotificationCommitGuard<'_>>,
        wrote_records: bool,
    ) -> Result<(), SQLError> {
        committed.data_snapshot.publish_identifiers();
        committed.release_relation_writes(0);
        if stack.is_empty() {
            // Include the just-committed heap writes when transaction completion
            // consumes a pending statistics flush.
            std::mem::take(&mut committed.relation_writes)
                .commit(&self.session.cumulative, &self.statistics.cumulative);
            // Storage has confirmed publication. Later cache/notification cleanup
            // may fail, but cannot change this commit into a rollback.
            self.record_transaction_completion(super::ExecutionCompletion::Committed);
            self.session.release_transaction_object_state();
        }
        if committed.storage_savepoint.is_none() {
            committed.prepared_changes.invalidate_with_routines(
                self.session.prepared.write().values_mut(),
                &self.session.routine_bodies,
            );
            self.session.state.write().graph_overlay = None;
            self.restore_local_runtime_parameters();
            let publication_result = self.row_locks.publish_row_changes(
                self.session_id,
                committed.row_changes.iter().map(|change| change.pending),
            );
            // A snapshot that sees these rows must no longer count their writer
            // as running. Retire subtransactions before their parent XID.
            for xid in committed.xid_levels.drain(..).rev().flatten() {
                drop(xid);
            }
            let data_only = wrote_records
                && self.epochs.table_data.dirty.load(Ordering::Acquire)
                && !self.epochs.table_catalog.dirty.load(Ordering::Acquire)
                && !self.epochs.catalog_registry.dirty.load(Ordering::Acquire);
            let own_definitions = wrote_records
                && (self.epochs.table_catalog.dirty.load(Ordering::Acquire)
                    || self.epochs.catalog_registry.dirty.load(Ordering::Acquire));
            // A new snapshot must see the receipt and epochs together with
            // the records. Session cache adoption can open another transaction
            // and consume the provider's receipt, so it runs after publication.
            if data_only {
                self.publish_statistics_receipt(&mut committed);
            }
            self.publish_committed_transaction_epochs();
            drop(change_publication);
            self.row_locks.release_transaction(self.session_id);
            if data_only {
                self.adopt_own_commit_revisions();
            } else if own_definitions {
                self.adopt_own_catalog_commit_revisions();
            }
            if committed.schedule_statistics {
                self.start_automatic_statistics();
            }
            let notification_result = notification_commit.map_or(Ok(()), |notification_commit| {
                self.commit_notification_state(notification_commit, &committed)
            });
            self.session.portals.lock().retain(|_, portal| {
                portal.snapshot = None;
                portal.holdable
            });
            publication_result?;
            notification_result?;
        }
        let nested_savepoint = committed.storage_savepoint;
        if let Some(parent) = stack.last_mut() {
            for xid in committed.xid_levels.drain(..).flatten() {
                xid.subcommit();
            }
            parent
                .active_relation_writes()
                .release(committed.relation_writes);
            parent.prepared_changes.append(committed.prepared_changes);
            parent.next_lock_mark = parent.next_lock_mark.max(committed.next_lock_mark);
            parent.constraint_modes = committed.constraint_modes;
            parent.row_changes.extend(committed.row_changes);
            Self::merge_statistics_changes(
                &mut parent.statistics_changes,
                committed.statistics_changes,
            );
            parent.deferred_constraint_checks = committed.deferred_constraint_checks;
            parent.deferred_constraint_trigger_events =
                committed.deferred_constraint_trigger_events;
            parent.merge_pending_listen_actions(committed.pending_listen_actions);
            parent.merge_pending_notifications(committed.pending_notifications);
            parent.first_snapshot_set |= committed.first_snapshot_set;
        }
        if let Some(savepoint) = nested_savepoint {
            // The parent keeps the nested frame's changes.
            super::fixed_identities::follow_identities(stack, |identities| {
                identities.release(savepoint)
            });
        }
        Ok(())
    }

    fn publish_statistics_receipt(&self, frame: &mut TransactionFrame) {
        let (Some(target), Some(backend)) = (
            frame.statistics_target.take(),
            self.storage.backend.as_ref(),
        ) else {
            return;
        };
        if let Ok(Some(commit)) = backend.committed_data_revision() {
            *self.statistics.publication.lock() = Some(crate::statistics::StatisticsPublication {
                target: *target,
                commit,
            });
        }
    }

    pub(super) fn publish_committed_transaction_epochs(&self) {
        if self.epochs.table_catalog.dirty.load(Ordering::Acquire) {
            self.publish_table_catalog_changes();
        }
        if self.epochs.catalog_registry.dirty.load(Ordering::Acquire) {
            self.publish_catalog_registry_changes();
        }
        if self.epochs.table_data.dirty.load(Ordering::Acquire) {
            self.publish_table_data_changes();
        }
    }
}
