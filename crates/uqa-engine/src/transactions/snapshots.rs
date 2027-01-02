//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transaction data snapshots and rollback restoration.

use super::{
    Engine, EngineDataSnapshot, SQLError, SessionStateSnapshot, StorageSavepointId,
    TransactionFrame, TransactionFrameKind,
};
use crate::TableDataSnapshot;
use std::collections::BTreeMap;
use std::sync::Arc;

mod table;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod capture;

/// Only an original committed boundary owns backup sources; private generations retain undo state alone.
#[derive(Clone, Copy)]
pub(super) enum SnapshotBoundary {
    CommittedOriginal,
    PrivateUndo,
}

/// SQL can allocate row identities while staging a mutation, before the
/// writer owns its first row. Keep the local floors private until promotion
/// or commit so rollback and committed captures still see the originals.
#[derive(Default)]
pub(crate) struct StagedIdentifiers(BTreeMap<[u8; 16], (Arc<crate::TableState>, u128)>);

impl StagedIdentifiers {
    fn next_id(&mut self, table: &Arc<crate::TableState>) -> &mut u128 {
        &mut self
            .0
            .entry(table.object_id())
            .or_insert_with(|| (Arc::clone(table), *table.next_id.read()))
            .1
    }

    fn publish(&mut self) {
        for (table, floor) in std::mem::take(&mut self.0).into_values() {
            *table.next_id.write() = floor;
        }
    }
}

pub(crate) enum FrameDataSnapshot {
    Deferred(StagedIdentifiers),
    Captured(Arc<EngineDataSnapshot>),
    StorageSavepoint,
}

impl FrameDataSnapshot {
    pub(super) fn outer(engine: &Engine, kind: TransactionFrameKind) -> Result<Self, SQLError> {
        if matches!(
            kind,
            TransactionFrameKind::ImplicitStatement | TransactionFrameKind::SQLBatch
        ) {
            Ok(Self::Deferred(StagedIdentifiers::default()))
        } else {
            engine
                .snapshot_transaction_data(SnapshotBoundary::CommittedOriginal)
                .map(Self::Captured)
        }
    }

    pub(super) fn nested(
        engine: &Engine,
        stack: &[TransactionFrame],
        savepoint: StorageSavepointId,
    ) -> Result<Self, SQLError> {
        if let Some(backend) = &engine.storage.backend {
            if !Engine::backend_savepoints_deferred(stack) {
                backend
                    .savepoint(savepoint)
                    .map_err(|error| Engine::storage_tx_error("nested BEGIN savepoint", &error))?;
            }
            Ok(Self::StorageSavepoint)
        } else {
            engine
                .snapshot_transaction_data(SnapshotBoundary::PrivateUndo)
                .map(Self::Captured)
        }
    }

    pub(super) fn publish_identifiers(&mut self) {
        if let Self::Deferred(identifiers) = self {
            identifiers.publish();
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&Arc<EngineDataSnapshot>> {
        match self {
            Self::Captured(snapshot) => Some(snapshot),
            Self::Deferred(_) | Self::StorageSavepoint => None,
        }
    }
}

impl TransactionFrame {
    /// Select the outer frame's originals under transaction admission, before its first private mutation, autonomous sequence write or committed capture.
    pub(crate) fn select_original_data(&mut self, engine: &Engine) -> Result<(), SQLError> {
        if let FrameDataSnapshot::Deferred(identifiers) = &mut self.data_snapshot {
            let original = engine.snapshot_transaction_data(SnapshotBoundary::CommittedOriginal)?;
            self.nontransactional_sequence_values =
                Engine::transaction_sequence_values(Some(&original));
            identifiers.publish();
            self.data_snapshot = FrameDataSnapshot::Captured(original);
        }
        Ok(())
    }
}

impl Drop for crate::EngineSnapshotData {
    fn drop(&mut self) {
        // Retire immutable membership while its component source owners still exist.
        drop(self.sources.take());
    }
}

impl crate::EngineSnapshotData {
    pub(crate) fn memory_graphs(&self) -> Option<&crate::state::MemoryGraphCatalog> {
        self.sources
            .as_ref()
            .map(crate::state::SnapshotSources::graphs)
            .or(self.private_graphs.as_ref())
    }
}
#[cfg(test)]
mod tests;

impl Engine {
    pub(crate) fn with_identifier_floor<T>(
        &self,
        table: &Arc<crate::TableState>,
        apply: impl FnOnce(&mut u128) -> T,
    ) -> T {
        // Durable identifiers are reserved independently of transaction undo.
        if self.storage.backend.is_none()
            || table.persistence == uqa_sql::ast::RelationPersistence::Temporary
        {
            let mut frames = self.session.transactions.lock();
            if let Some(FrameDataSnapshot::Deferred(identifiers)) =
                frames.first_mut().map(|frame| &mut frame.data_snapshot)
            {
                return apply(identifiers.next_id(table));
            }
        }
        apply(&mut table.next_id.write())
    }

    pub(crate) fn select_transaction_undo(&self) -> Result<(), SQLError> {
        if let Some(frame) = self.session.transactions.lock().first_mut() {
            frame.select_original_data(self)?;
        }
        Ok(())
    }

    pub(super) fn snapshot_transaction_data(
        &self,
        boundary: SnapshotBoundary,
    ) -> Result<Arc<EngineDataSnapshot>, SQLError> {
        let mut tables = BTreeMap::new();
        let mut owners = BTreeMap::new();
        let generation = self
            .storage
            .memory_capture
            .as_ref()
            .filter(|_| matches!(boundary, SnapshotBoundary::CommittedOriginal))
            .map(|physical| {
                (
                    uqa_storage::memory_capture::MemoryCaptureRegistry::new(),
                    physical,
                )
            });
        {
            let live = self.storage.tables.read();
            let mut capture = |name: &uqa_core::RelationIdentity,
                               table: &Arc<crate::TableState>|
             -> Result<(), SQLError> {
                let registry = generation
                    .as_ref()
                    .map(|(rows, _)| rows)
                    .filter(|_| table.persistence != uqa_sql::ast::RelationPersistence::Temporary);
                tables.insert(name.clone(), TableDataSnapshot::capture(table, registry)?);
                owners.insert(name.clone(), table.clone());
                Ok(())
            };
            if self.storage.backend.is_some() {
                // SQL binds temporary relations to the session's namespace
                // pair. Seek those ordered ranges instead of enumerating all
                // persistent tables at every transaction and savepoint.
                let schema = self.temporary_schema_name();
                let toast =
                    uqa_sql::catalog::temporary_namespace::temporary_toast_schema_name(&schema);
                for namespace in [schema, toast] {
                    let first = uqa_core::RelationIdentity::new(namespace, String::new());
                    for (name, table) in live.range_from(std::ops::Bound::Included(&first)) {
                        if name.schema != first.schema {
                            break;
                        }
                        if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
                            capture(name, table)?;
                        }
                    }
                }
            } else {
                for (name, table) in live.iter() {
                    capture(name, table)?;
                }
            }
        }
        let durable = self.durable.snapshot();
        let private_graphs = (self.storage.backend.is_none() && generation.is_none())
            .then(|| crate::state::MemoryGraphCatalog::from_snapshot(durable.graphs.clone()));
        let sources = generation
            .map(|(rows, physical)| {
                crate::state::SnapshotSources::new(rows, physical, &tables, &durable)
            })
            .transpose()
            .map_err(|error| Self::storage_tx_error("snapshot table source membership", &error))?;
        Ok(Arc::new(EngineDataSnapshot {
            table_owners: owners,
            data: std::sync::Arc::new(crate::EngineSnapshotData {
                tables,
                memory_membership: self.storage.tables.memory_snapshot(),
                sources,
                private_graphs,
                durable,
            }),
            foreign_memory_tables: self.extensions.foreign_memory_tables.read().clone(),
        }))
    }

    /// Memory-engine rollback path: snapshots only exist when no persistent
    /// backend is attached, except for session-local temporary tables. These
    /// store operations remain fallible so a restore failure cannot leave a
    /// half-restored engine behind a successful-looking rollback.
    pub(super) fn restore_transaction_data(
        &self,
        snapshot: &EngineDataSnapshot,
        catalog_unchanged: bool,
    ) -> Result<(), SQLError> {
        self.clear_bayesian_params_cache();
        if !catalog_unchanged && snapshot.data.memory_membership.is_none() {
            let mut tables = self.storage.tables.write();
            tables
                .retain(|name, table| {
                    snapshot.table_owners.contains_key(name)
                        || (self.storage.backend.is_some()
                            && table.persistence != uqa_sql::ast::RelationPersistence::Temporary)
                })
                .map_err(|err| Self::storage_tx_error("ROLLBACK table membership", &err))?;
            for (name, table) in &snapshot.table_owners {
                // DROP followed by same-name CREATE installs another object; undo must restore the captured incarnation as well as its contents.
                tables
                    .insert(name.clone(), table.clone())
                    .map_err(|err| Self::storage_tx_error("ROLLBACK table membership", &err))?;
            }
        }
        for (name, table_snapshot) in &snapshot.data.tables {
            let table = &snapshot.table_owners[name];
            table.security.restore(&table_snapshot.security);
            table_snapshot.restore_stores(table)?;
            table.fts_fields.restore(&table_snapshot.fts_fields);
            table.columns.restore(&table_snapshot.columns);
            table
                .columns_declared
                .restore(&table_snapshot.columns_declared);
            table
                .heap_retirements
                .restore(&table_snapshot.heap_retirements);
            table.next_id.restore(&table_snapshot.next_id);
            table
                .maps_integer_keys
                .restore(&table_snapshot.maps_integer_keys);
            table.analyzer.restore(&table_snapshot.analyzer);
            table.column_stats.restore(&table_snapshot.column_stats);
            table
                .column_stats_loaded
                .restore(&table_snapshot.column_stats_loaded);
            table
                .column_stats_dirty
                .restore(&table_snapshot.column_stats_dirty);
            table
                .statistics_maintenance
                .restore(&table_snapshot.statistics_maintenance);
            table.table_checks.restore(&table_snapshot.table_checks);
            table.row_security.restore(&table_snapshot.row_security);
            table.foreign_keys.restore(&table_snapshot.foreign_keys);
            table
                .storage_options
                .restore(&table_snapshot.storage_options);
            table
                .key_constraints
                .restore(&table_snapshot.key_constraints);
            table.hierarchy.restore(&table_snapshot.hierarchy);
            table
                .row_type_array_name
                .restore(&table_snapshot.row_type_array_name);
            table
                .dropped_attributes
                .restore(&table_snapshot.dropped_attributes);
            table
                .value_indexes
                .write()
                .restore(&table_snapshot.value_indexes.read())
                .map_err(|error| Engine::storage_tx_error("restore value-index sources", &error))?;
            table.doc_count_cache.store(
                table_snapshot.doc_count_cache,
                std::sync::atomic::Ordering::Release,
            );
            table.doc_count_dirty.store(
                table_snapshot.doc_count_dirty,
                std::sync::atomic::Ordering::Release,
            );
        }
        if let Some(membership) = &snapshot.data.memory_membership {
            self.storage
                .tables
                .restore_memory(
                    membership,
                    snapshot
                        .table_owners
                        .iter()
                        .map(|(name, table)| (name.clone(), table.clone())),
                )
                .map_err(|error| {
                    Self::storage_tx_error("ROLLBACK table source publication", &error)
                })?;
        }
        let graphs = snapshot
            .data
            .memory_graphs()
            .map(crate::state::MemoryGraphCatalog::snapshot);
        self.durable.restore_with_graphs(
            &snapshot.data.durable,
            graphs.as_ref().unwrap_or(&snapshot.data.durable.graphs),
        );
        if !catalog_unchanged {
            self.clear_regtype_output_cache();
        }
        *self.extensions.foreign_memory_tables.write() = snapshot.foreign_memory_tables.clone();
        Ok(())
    }
}

impl TableDataSnapshot {
    fn restore_stores(&self, table: &crate::TableState) -> Result<(), SQLError> {
        let document_store = self
            .document_store
            .read()
            .writable_snapshot()
            .map_err(|err| Engine::storage_tx_error("ROLLBACK document restore", &err))?;
        let inverted_index = self
            .inverted_index
            .read()
            .writable_snapshot()
            .map_err(|err| Engine::storage_tx_error("ROLLBACK FTS restore", &err))?;
        let mut vector_indexes = BTreeMap::new();
        for (field, index) in self.vector_indexes.read().iter() {
            vector_indexes.insert(
                field.clone(),
                index
                    .writable_snapshot()
                    .map_err(|err| Engine::storage_tx_error("ROLLBACK vector restore", &err))?,
            );
        }
        *table.document_store.write() = document_store.into();
        *table.storage_generation.write() = **self.storage_generation;
        *table.inverted_index.write() = inverted_index.into();
        table
            .vector_indexes
            .write()
            .live_mut()
            .and_then(|mut indexes| indexes.replace(vector_indexes))
            .map_err(|error| Engine::storage_tx_error("ROLLBACK vector registrations", &error))?;
        Ok(())
    }
}

impl Engine {
    pub(super) fn snapshot_session_state(&self) -> SessionStateSnapshot {
        #[cfg(test)]
        tests::SESSION_SNAPSHOTS.set(tests::SESSION_SNAPSHOTS.get() + 1);
        let (values, statement_cache) = {
            let state = self.session.state.read();
            (state.values.clone(), state.sql_statement_cache.checkpoint())
        };
        SessionStateSnapshot {
            catalog: super::RollbackCatalog::capture(self),
            values,
            large_object_descriptor_mark: self.session.large_object_descriptors.lock().mark(),
            statement_cache,
            portal_names: self.session.portals.lock().keys().cloned().collect(),
            command_overlays: self
                .session
                .command_mutation_overlays
                .lock()
                .iter()
                .map(uqa_execution::mutation::overlay::CommandMutationOverlay::checkpoint)
                .collect(),
        }
    }

    pub(super) fn restore_session_state(&self, snapshot: &SessionStateSnapshot) {
        let mut restored = snapshot.values.clone();
        for (overlay, checkpoint) in self
            .session
            .command_mutation_overlays
            .lock()
            .iter_mut()
            .zip(&snapshot.command_overlays)
        {
            overlay.restore(checkpoint);
        }
        let mut current = self.session.state.write();
        // Sequence DDL can restore an old object and its session value, while
        // DISCARD SEQUENCES must remain effective across every rollback boundary.
        if current.sequence_discard_generation != snapshot.values.sequence_discard_generation {
            restored.sequence_currvals = std::mem::take(&mut current.sequence_currvals);
            restored.last_sequence = current.last_sequence.take();
            restored.sequence_discard_generation = current.sequence_discard_generation;
        }
        current.values = restored;
        current
            .sql_statement_cache
            .restore(&snapshot.statement_cache);
        drop(current);
        self.session
            .large_object_descriptors
            .lock()
            .rollback_to(snapshot.large_object_descriptor_mark);
        self.session
            .portals
            .lock()
            .retain(|name, _| snapshot.portal_names.contains(name));
    }

    /// Registry restoration must resolve graph names against the same boundary as the already rolled-back provider, before the remaining session state is restored.
    pub(super) fn restore_graph_transaction_overlay(&self, snapshot: &SessionStateSnapshot) {
        self.session
            .state
            .write()
            .graph_overlay
            .clone_from(&snapshot.values.graph_overlay);
    }
}
