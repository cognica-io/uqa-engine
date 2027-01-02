//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lend the session's prepared registry and current transaction log to catalog invalidation scheduling.

use super::MutationCoordinator;
use uqa_execution::statement::prepared::invalidation::PreparedCatalogChange;

impl MutationCoordinator<'_> {
    pub(crate) fn note_prepared_catalog_change(&self, change: PreparedCatalogChange) {
        self.runtime.invalidate_catalog_views();
        self.note_plan_dependency_change(change);
    }

    /// Measurements affect plans but are read separately from the immutable
    /// table declarations. Both changes participate in transaction undo.
    pub(crate) fn note_plan_dependency_change(&self, change: PreparedCatalogChange) {
        if let Some(frame) = self.session.transactions.lock().last_mut() {
            frame.prepared_changes.record(change);
        }
        self.invalidate_plan_dependents(change);
    }

    /// Incoming snapshot changes are already committed. They have no
    /// transaction-local undo entry, even under a command snapshot.
    pub(crate) fn invalidate_plan_dependents(&self, change: PreparedCatalogChange) {
        if let PreparedCatalogChange::Routine(identity) = change {
            self.session.cumulative.routine_changed(identity);
        }
        change.invalidate_with_routines(
            self.session.prepared.write().values_mut(),
            &self.session.routine_bodies,
        );
    }
    pub(crate) fn note_prepared_relation_change(&self, relation: &uqa_core::RelationIdentity) {
        let oid = self
            .storage
            .tables
            .read()
            .get(relation)
            .map(|table| table.relation_oids().relation)
            .or_else(|| {
                self.durable
                    .views
                    .read()
                    .get(relation)
                    .map(|view| view.relation_oids().relation)
            })
            .or_else(|| {
                self.durable
                    .foreign_catalog
                    .tables()
                    .get(relation)
                    .map(|table| table.relation_oids().relation)
            })
            .or_else(|| {
                let catalog = self.durable.sequences.read();
                catalog
                    .object_id(relation)
                    .and_then(|identity| u32::try_from(catalog.catalog_oid(identity)).ok())
            });
        if let Some(oid) = oid {
            self.note_prepared_catalog_change(PreparedCatalogChange::Relation(oid));
        }
    }
    pub(crate) fn note_prepared_table_change(&self, table: &crate::TableState) {
        self.note_prepared_catalog_change(PreparedCatalogChange::Relation(
            table.relation_oids().relation,
        ));
    }
}
