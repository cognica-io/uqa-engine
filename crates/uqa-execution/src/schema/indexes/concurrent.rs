//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe one set of virtual transactions for each concurrent index barrier.

use super::progress::{BuildEvent, IndexBuildProgress};
use crate::row_locks::{LockTarget, RelationLockMode, RowLockManager, TransactionLockId};
use std::collections::BTreeSet;
use uqa_sql::catalog::backend_progress::create_index::Phase;
use uqa_sql::SQLError;

/// A barrier snapshots the conflicting owners once. Later transactions have already seen the newer definition and cannot prolong this phase.
pub struct Participants<'a> {
    pub locks: &'a RowLockManager,
    pub session: u64,
    pub pid: i32,
    pub cancel: &'a uqa_core::CancellationToken,
    pub progress: Option<&'a dyn IndexBuildProgress>,
}

enum Barrier {
    BeforeBuild,
    BeforeValidation,
    OldSnapshots(crate::row_locks::TransactionSnapshot),
    BeforeMarkDead,
    BeforeDrop,
}

impl Participants<'_> {
    fn phase(&self, phase: Phase, current: &PendingIndex) {
        let index = if phase == Phase::WaitBeforeBuild {
            current.initial_oid
        } else {
            current.binding.identity.oid
        };
        self.report(BuildEvent::Phase {
            phase,
            index,
            method: current.method.oid,
        });
    }

    fn report(&self, event: BuildEvent) {
        if let Some(progress) = self.progress {
            progress.report(event);
        }
    }

    fn snapshot_holders(
        &self,
        snapshot: &crate::row_locks::TransactionSnapshot,
    ) -> Result<BTreeSet<i32>, SQLError> {
        Ok(self
            .locks
            .backend_activity(None)?
            .iter()
            .filter(|row| {
                row.activity
                    .snapshot_xmin
                    .is_some_and(|xmin| snapshot.includes_horizon(xmin))
            })
            .map(|row| row.pid)
            .collect())
    }

    fn wait(&self, barrier: Barrier, heap: u32, index: &PendingIndex) -> Result<(), SQLError> {
        let phase = match barrier {
            Barrier::BeforeBuild => Phase::WaitBeforeBuild,
            Barrier::BeforeValidation => Phase::WaitBeforeValidation,
            Barrier::OldSnapshots(_) => Phase::WaitOldSnapshots,
            Barrier::BeforeMarkDead => Phase::WaitBeforeMarkDead,
            Barrier::BeforeDrop => Phase::WaitBeforeDrop,
        };
        self.phase(phase, index);
        let locks = self.locks.observed_locks()?;
        let mut holders = if let Barrier::OldSnapshots(snapshot) = &barrier {
            self.snapshot_holders(snapshot)?
        } else {
            let mode = if matches!(barrier, Barrier::BeforeBuild | Barrier::BeforeValidation) {
                RelationLockMode::Share
            } else {
                RelationLockMode::AccessExclusive
            };
            locks
                .iter()
                .filter(|held| {
                    held.wait_started.is_none()
                        && held.target == LockTarget::RelationOid(heap)
                        && mode.conflicts_with(held.mode)
                })
                .map(|held| held.pid)
                .collect()
        };
        let transactions = locks
            .iter()
            .filter_map(|held| {
                if let LockTarget::Transaction(TransactionLockId::Virtual(id)) = held.target {
                    if held.wait_started.is_none()
                        && held.pid != self.pid
                        && holders.contains(&held.pid)
                    {
                        return Some((id, held.pid));
                    }
                }
                None
            })
            .collect::<BTreeSet<_>>();
        let total = i64::try_from(transactions.len())
            .map_err(|_| SQLError::Internal("virtual transaction count overflow".into()))?;
        for (done, (id, pid)) in (0..).zip(transactions) {
            // A backend can release a snapshot while retaining its virtual transaction. Once it drops out of this cohort it cannot rejoin it.
            if let Barrier::OldSnapshots(snapshot) = &barrier {
                if done != 0 && holders.contains(&pid) {
                    let active = self.snapshot_holders(snapshot)?;
                    holders.retain(|pid| active.contains(pid));
                }
            }
            if holders.contains(&pid) {
                self.report(BuildEvent::Lockers { total, done, pid });
                self.locks
                    .wait_for_virtual_transaction(self.session, id, self.cancel)?;
            }
            self.report(BuildEvent::Lockers {
                total,
                done: done + 1,
                pid: 0,
            });
        }
        Ok(())
    }
}

use super::{
    creation::{IndexBuildCommand, IndexCreationContext},
    references::PreparedIndexMetadata,
    registry::{self, builds::PreparedBuild, IndexRegistryContext},
};
use crate::{
    catalog::index::index_definition,
    maintenance::reindex::address,
    row_locks::{
        binding::{acquire_relation, RelationLockSession},
        ScopedRelationLock,
    },
};
use uqa_core::RelationIdentity;
use uqa_sql::catalog::{
    access_methods::{stored_index_method, AccessMethod, BTREE},
    index::{IndexCatalogIdentity, IndexState},
};
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

fn failure(error: SQLError) -> StorageBackendError {
    crate::storage_errors::catalog_read_error("concurrent index build", error)
}

pub struct PendingIndex {
    pub row: CatalogIndexRow,
    pub binding: IndexCatalogIdentity,
    pub original: Option<RelationIdentity>,
    pub initial_oid: i64,
    pub method: AccessMethod,
}

pub(super) fn derived_name(
    creation: &IndexCreationContext<'_>,
    source: &RelationIdentity,
    suffix: &str,
    available_in_batch: impl Fn(&str) -> bool,
) -> StorageBackendResult<RelationIdentity> {
    let name = uqa_sql::schema::indexes::names::allocate_derived_name(
        creation.names,
        source,
        "",
        suffix,
        available_in_batch,
    )
    .map_err(failure)?;
    let relation = RelationIdentity::new(&source.schema, name);
    creation
        .creation
        .reserve_name(&relation.qualified_name())
        .map_err(failure)?;
    Ok(relation)
}

fn access_method(row: &CatalogIndexRow) -> StorageBackendResult<AccessMethod> {
    stored_index_method(&row.index_type)
        .copied()
        .ok_or_else(|| StorageBackendError::Other("missing index access method".into()))
}

impl PendingIndex {
    pub fn created(
        registry: &IndexRegistryContext<'_>,
        relation: &RelationIdentity,
    ) -> StorageBackendResult<Self> {
        let row = registry
            .publication
            .index_catalog()
            .get(relation)
            .cloned()
            .ok_or_else(|| StorageBackendError::Other("new index disappeared".into()))?;
        let binding = address(&row).map_err(failure)?;
        Ok(Self {
            initial_oid: binding.identity.oid,
            method: access_method(&row)?,
            row,
            binding,
            original: None,
        })
    }

    /// Select every method before registering the first replacement. An unavailable second writer rejects the entire batch.
    pub fn replacements(
        registry: &IndexRegistryContext<'_>,
        creation: &IndexCreationContext<'_>,
        rows: &[CatalogIndexRow],
    ) -> StorageBackendResult<Vec<Self>> {
        let methods = rows
            .iter()
            .map(|row| {
                let method = access_method(row)?;
                if !method.supports_concurrent_replacement() {
                    return Err(failure(SQLError::Routine {
                        sqlstate: "0A000".into(),
                        message: format!(
                            r#"access method "{}" does not support concurrent index replacement"#,
                            method.name
                        ),
                    }));
                }
                Ok(method)
            })
            .collect::<StorageBackendResult<Vec<_>>>()?;
        rows.iter()
            .zip(methods)
            .map(|(row, method)| Self::replacement(registry, creation, row, method))
            .collect()
    }

    fn replacement(
        registry: &IndexRegistryContext<'_>,
        creation: &IndexCreationContext<'_>,
        old: &CatalogIndexRow,
        method: AccessMethod,
    ) -> StorageBackendResult<Self> {
        let mut row = old.clone();
        row.relation = derived_name(creation, &old.relation, "ccnew", |_| true)?;
        let mut definition = index_definition(old)?;
        let initial_oid = address(old).map_err(failure)?.identity.oid;
        definition.catalog = None;
        definition.file_node = None;
        definition.state = IndexState::Building;
        definition.clustered = false;
        definition.relationships = uqa_sql::catalog::index::IndexRelationships::default();
        let table = RelationIdentity::from_legacy_name(&old.table_name)
            .map_err(StorageBackendError::Other)?;
        let definition =
            super::registration::prepare(registry.identities, &row.relation, &table, &definition)
                .map_err(failure)?;
        row.definition_json = Some(serde_json::to_string(&definition)?);
        let binding = address(&row).map_err(failure)?;
        registry::lifecycle::register(registry, row.clone())?;
        Ok(Self {
            row,
            binding,
            original: Some(old.relation.clone()),
            method,
            initial_oid,
        })
    }

    pub(super) fn current(
        &self,
        registry: &IndexRegistryContext<'_>,
        expected: IndexState,
    ) -> StorageBackendResult<CatalogIndexRow> {
        let current = registry.publication.index_catalog();
        let row = current
            .get(&self.row.relation)
            .ok_or_else(|| StorageBackendError::Other("pending index disappeared".into()))?;
        let definition = index_definition(row)?;
        if definition.state != expected || definition.catalog.as_ref() != Some(&self.binding) {
            return Err(StorageBackendError::Other(
                "pending index has another identity or publication state".into(),
            ));
        }
        Ok(row.clone())
    }

    /// B-tree key projection is read-only. Other access methods write through their provider during the scan.
    pub fn projects_before_write(&self) -> bool {
        self.method == BTREE
    }

    pub fn build(
        &self,
        registry: &IndexRegistryContext<'_>,
        creation: &IndexCreationContext<'_>,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<()> {
        let row = self.current(registry, IndexState::Building)?;
        let _owner = creation
            .publication
            .index_owner_scope(&row.table_name)
            .map_err(failure)?;
        if let Some(mut build) = PreparedBuild::select(&row)? {
            build.statement.mode = uqa_sql::ast::IndexBuildMode::Concurrent;
            build.run(registry, progress)?;
            registry.publication.rebuild_index(
                &row,
                &self.binding,
                IndexBuildCommand {
                    statement: &build.statement,
                    builder: build.builder,
                    keys: &creation.unique,
                    progress,
                },
            )?;
        }
        transition(registry, &[row], IndexState::Ready)
    }
}

fn hold<'a>(
    session: &'a dyn RelationLockSession,
    name: &str,
) -> StorageBackendResult<ScopedRelationLock<'a>> {
    Ok(
        acquire_relation(session, name, RelationLockMode::ShareUpdateExclusive, false)
            .map_err(failure)?
            .across_transactions(),
    )
}

pub fn validate_or_swap(
    registry: &IndexRegistryContext<'_>,
    creation: &IndexCreationContext<'_>,
    indexes: &[PendingIndex],
) -> StorageBackendResult<Vec<CatalogIndexRow>> {
    if let [index] = indexes {
        if index.original.is_none() {
            let row = index.current(registry, IndexState::Ready)?;
            transition(registry, &[row], IndexState::Valid)?;
            return Ok(Vec::new());
        }
    }
    registry::rotation::swap(registry, creation, indexes)
}

pub fn retire(
    registry: &IndexRegistryContext<'_>,
    former: &[CatalogIndexRow],
) -> StorageBackendResult<()> {
    transition(registry, former, IndexState::Dead)
}

fn transition(
    registry: &IndexRegistryContext<'_>,
    rows: &[CatalogIndexRow],
    next: IndexState,
) -> StorageBackendResult<()> {
    let current = registry.publication.index_catalog();
    let mut updates = Vec::with_capacity(rows.len());
    for row in rows {
        let actual = current.get(&row.relation).ok_or_else(|| {
            StorageBackendError::Other("index disappeared during publication".into())
        })?;
        let mut definition = index_definition(actual)?;
        if definition.catalog.as_ref() != Some(&address(row).map_err(failure)?)
            || !matches!(
                (definition.state, next),
                (IndexState::Building, IndexState::Ready | IndexState::Dead)
                    | (IndexState::Ready, IndexState::Valid | IndexState::Dead)
            )
        {
            return Err(StorageBackendError::Other(
                "invalid index publication transition".into(),
            ));
        }
        definition.state = next;
        let mut replacement = actual.clone();
        replacement.definition_json = Some(serde_json::to_string(&definition)?);
        updates.push(replacement);
    }
    PreparedIndexMetadata::from_updates(current.as_ref(), updates)?.publish(registry.publication)
}

/// Session-level relation locks bridge the gaps between independent catalog commits.
pub struct ConcurrentBuild<'a> {
    indexes: Vec<PendingIndex>,
    _locks: Vec<ScopedRelationLock<'a>>,
}

pub trait Transactions {
    fn build(
        &self,
        index: &PendingIndex,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<()>;
    fn validate(
        &self,
        index: &PendingIndex,
        participants: &Participants<'_>,
    ) -> StorageBackendResult<crate::row_locks::TransactionSnapshot>;
    fn publish(&self, indexes: &[PendingIndex]) -> StorageBackendResult<Vec<CatalogIndexRow>>;
    fn retire(&self, former: &[CatalogIndexRow]) -> StorageBackendResult<()>;
    fn remove(&self, former: &[CatalogIndexRow]) -> StorageBackendResult<()>;
}

impl<'a> ConcurrentBuild<'a> {
    pub fn new(
        session: &'a dyn RelationLockSession,
        indexes: Vec<PendingIndex>,
    ) -> StorageBackendResult<Self> {
        let Some(first) = indexes.first() else {
            return Err(StorageBackendError::Other(
                "concurrent build has no index".into(),
            ));
        };
        let mut locks = vec![hold(session, &first.row.table_name)?];
        for index in &indexes {
            if index.row.table_name != first.row.table_name {
                return Err(StorageBackendError::Other(
                    "concurrent build crossed table boundaries".into(),
                ));
            }
            locks.push(hold(session, &index.row.relation.qualified_name())?);
            if let Some(old) = &index.original {
                locks.push(hold(session, &old.qualified_name())?);
            }
        }
        Ok(Self {
            indexes,
            _locks: locks,
        })
    }

    pub fn first(&self) -> &PendingIndex {
        &self.indexes[0]
    }

    pub fn run(
        self,
        transactions: &dyn Transactions,
        participants: &Participants<'_>,
        heap: u32,
    ) -> StorageBackendResult<()> {
        let wait = |phase, index| participants.wait(phase, heap, index).map_err(failure);
        let mut current = self.first();
        wait(Barrier::BeforeBuild, current)?;
        for index in &self.indexes {
            current = index;
            participants.phase(Phase::Build, index);
            transactions.build(index, participants.progress)?;
        }
        wait(Barrier::BeforeValidation, current)?;
        for index in &self.indexes {
            current = index;
            let snapshot = transactions.validate(index, participants)?;
            wait(Barrier::OldSnapshots(snapshot), current)?;
        }
        let former = transactions.publish(&self.indexes)?;
        if !former.is_empty() {
            wait(Barrier::BeforeMarkDead, current)?;
            transactions.retire(&former)?;
            wait(Barrier::BeforeDrop, current)?;
            transactions.remove(&former)?;
        }
        Ok(())
    }
}

pub fn remove(
    registry: &IndexRegistryContext<'_>,
    former: &[CatalogIndexRow],
) -> StorageBackendResult<()> {
    for row in former {
        let removed = registry::lifecycle::remove(registry, &row.relation, false)?
            .ok_or_else(|| StorageBackendError::Other("retired index disappeared".into()))?;
        if address(&removed).map_err(failure)? != address(row).map_err(failure)?
            || index_definition(&removed)?.state != IndexState::Dead
        {
            return Err(StorageBackendError::Other(
                "removed index is not the retired object".into(),
            ));
        }
    }
    Ok(())
}

impl PendingIndex {
    /// The validator checks stored postings. Re-evaluating an expression here could observe a different result or call a user routine twice.
    pub fn validate(
        &self,
        participants: &Participants<'_>,
        fields: &[uqa_storage::ValueIndexKey],
        indexes: &crate::catalog::index::value::ValueIndexes,
        backend: Option<&dyn uqa_storage::PersistentStorageBackend>,
        control: &uqa_storage::read_control::StorageReadControl,
        documents: impl FnOnce() -> StorageBackendResult<Vec<uqa_core::DocId>>,
    ) -> StorageBackendResult<()> {
        participants.phase(Phase::ValidateScanIndex, self);
        let mut postings = Vec::new();
        for field in fields {
            let mut ids = uqa_core::memory::BudgetedVec::new(control.memory());
            if let Some(backend) = backend {
                let found = backend.visit_btree_index_entries(
                    &self.row.table_name,
                    field,
                    &mut |id, _| {
                        control.check()?;
                        ids.push(id)?;
                        Ok(())
                    },
                )?;
                if !found {
                    return Err(StorageBackendError::Other(format!(
                        "missing persisted index {field:?} during validation"
                    )));
                }
            } else {
                let values = indexes.get(field).ok_or_else(|| {
                    StorageBackendError::Other(format!("missing index {field:?} during validation"))
                })?;
                let captured = values.capture_values(control)?;
                ids.reserve(captured.len()?)?;
                captured.visit(&mut |id, _| {
                    ids.push(id)?;
                    Ok(())
                })?;
            }
            postings.push(ids);
        }
        participants.phase(Phase::ValidateSort, self);
        for ids in &mut postings {
            control.check()?;
            ids.sort_unstable();
        }
        participants.phase(Phase::ValidateScanTable, self);
        if let Some(progress) = participants.progress {
            let (blocks, _) = progress.heap_scan(&self.row.table_name)?;
            progress.report(BuildEvent::ValidationHeap { blocks });
        }
        let mut previous = None;
        let ids = documents()?;
        if postings.iter().any(|entries| entries.len() != ids.len()) {
            return Err(StorageBackendError::Other(
                "index and heap have different posting counts".into(),
            ));
        }
        for id in ids {
            control.check()?;
            if let Some(progress) = participants.progress {
                // Heap validation reports the current zero-based block number. Build scans count visited blocks.
                if let Some(location) = progress.location(&self.row.table_name, id)? {
                    let block = location.block();
                    if previous != Some(block) {
                        progress.report(BuildEvent::Visited {
                            blocks: i64::from(block),
                        });
                        previous = Some(block);
                    }
                }
            }
            if postings
                .iter()
                .any(|entries| entries.binary_search(&id).is_err())
            {
                return Err(StorageBackendError::Other(format!(
                    "index does not cover document {id}"
                )));
            }
        }
        Ok(())
    }
}
