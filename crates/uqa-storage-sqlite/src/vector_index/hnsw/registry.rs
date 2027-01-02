//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session-local visibility slots share a provider's latest immutable committed graph.

use std::sync::{Arc, Weak};

use parking_lot::{Mutex, RwLock};
use uqa_core::memory::BudgetedVec;
use uqa_storage::mvcc::{CommitSequence, DatabaseId, RecordCommitPublication};
use uqa_storage::vector_index::HNSWIndexParams;
use uqa_storage::StorageSessionAffinity;

use super::generation::CommittedGraph;
use super::{CachedGraph, GraphIdentity, NATIVE_GRAPH_FAMILIES};
use crate::mvcc::native::NativeSnapshot;
use crate::vector_index::native::identity::{identity_for, VectorIdentity};
use crate::Result;

mod affected;

// Registered provider/context descriptors are weak and bounded. Additional handles remain usable with ordinary local validation and caching.
const MAX_SLOTS: usize = 256;

#[derive(Default)]
pub(crate) struct HNSWGraphRegistry {
    slots: Mutex<Vec<Weak<HNSWGraphSlot>>>,
}

enum CacheScope {
    Committed,
    Session(StorageSessionAffinity),
    Retained,
}

pub(in crate::vector_index) struct HNSWGraphSlot {
    table: Box<str>,
    field: Box<str>,
    dimensions: u32,
    params: HNSWIndexParams,
    scope: CacheScope,
    shared: Option<Arc<HNSWGraphSlot>>,
    local: RwLock<LocalGraphs>,
    published: RwLock<Option<CommittedGraph>>,
}

#[derive(Default)]
struct LocalGraphs {
    selected: Option<CachedGraph>,
    // A private replacement must not drop the last lease on its committed source.
    original: Option<CachedGraph>,
}

impl CachedGraph {
    fn is_private(&self) -> bool {
        self.native().is_some_and(VectorIdentity::is_private)
    }

    fn native(&self) -> Option<&VectorIdentity> {
        match &self.identity {
            GraphIdentity::Native(identity) => Some(identity),
            GraphIdentity::Physical(_) => None,
        }
    }
}

impl HNSWGraphSlot {
    fn context(shared: Arc<Self>, scope: CacheScope, graph: Option<CachedGraph>) -> Arc<Self> {
        Arc::new(Self {
            table: shared.table.clone(),
            field: shared.field.clone(),
            dimensions: shared.dimensions,
            params: shared.params,
            scope,
            shared: Some(shared),
            local: RwLock::new(LocalGraphs {
                selected: graph,
                original: None,
            }),
            published: RwLock::new(None),
        })
    }

    pub(in crate::vector_index) fn retained(&self) -> Arc<Self> {
        Self::context(
            Arc::clone(self.shared.as_ref().expect("invoking graph context")),
            CacheScope::Retained,
            self.selected(),
        )
    }

    pub(super) fn selected(&self) -> Option<CachedGraph> {
        self.local.read().selected.clone()
    }

    pub(super) fn select(&self, selected: Option<CachedGraph>) {
        let mut local = self.local.write();
        let mut retired = std::mem::replace(
            &mut *local,
            LocalGraphs {
                selected,
                original: None,
            },
        );
        if local.selected.as_ref().is_some_and(CachedGraph::is_private) {
            local.original = retired
                .selected
                .take_if(|cached| {
                    cached
                        .native()
                        .is_some_and(|identity| !identity.is_private())
                })
                .or_else(|| retired.original.take());
        }
        drop(local);
    }

    pub(super) fn native_graph(&self, identity: &VectorIdentity) -> Option<CachedGraph> {
        let original = {
            let local = self.local.read();
            if let Some(current) = local
                .selected
                .as_ref()
                .filter(|graph| graph.native() == Some(identity))
            {
                return Some(current.clone());
            }
            local
                .original
                .as_ref()
                .filter(|graph| graph.native() == Some(identity))
                .cloned()
        };
        let cached = original.or_else(|| {
            self.shared
                .as_ref()?
                .published
                .read()
                .as_ref()?
                .upgrade()
                .filter(|graph| graph.native() == Some(identity))
        })?;
        self.select(Some(cached.clone()));
        Some(cached)
    }

    pub(in crate::vector_index) fn publish_committed(&self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let candidate = self
            .local
            .read()
            .selected
            .as_ref()
            .and_then(CommittedGraph::from_cached);
        let Some(candidate) = candidate else {
            return;
        };
        let mut current = shared.published.write();
        if current
            .as_ref()
            .is_some_and(|current| current.boundary > candidate.boundary)
        {
            return;
        }
        let retired = current.replace(candidate);
        drop(current);
        drop(retired);
    }

    fn native_identity(&self) -> Option<VectorIdentity> {
        if matches!(self.scope, CacheScope::Committed) {
            return self.published.read().as_ref()?.identity();
        }
        self.local.read().selected.as_ref()?.native().cloned()
    }

    fn promote(
        &self,
        expected: &VectorIdentity,
        visible: VectorIdentity,
        sequence: CommitSequence,
    ) {
        if matches!(self.scope, CacheScope::Committed) {
            if let Some(published) = self.published.write().as_mut() {
                published.promote(expected, visible, sequence);
            }
        } else {
            let mut cached = self.local.write();
            if let Some(CachedGraph {
                identity: GraphIdentity::Native(identity),
                native_boundary,
                ..
            }) = cached.selected.as_mut()
            {
                if identity == expected {
                    *identity = visible;
                    *native_boundary = Some(sequence);
                    let retired = cached.original.take();
                    drop(cached);
                    drop(retired);
                }
            }
        }
        self.publish_committed();
    }

    fn belongs_to(&self, affinity: &StorageSessionAffinity) -> bool {
        match &self.scope {
            CacheScope::Committed => true,
            CacheScope::Session(owner) => owner == affinity,
            CacheScope::Retained => false,
        }
    }
}

impl HNSWGraphRegistry {
    pub(in crate::vector_index) fn slot(
        &self,
        affinity: &StorageSessionAffinity,
        table: &str,
        field: &str,
        dimensions: u32,
        params: HNSWIndexParams,
    ) -> Arc<HNSWGraphSlot> {
        let mut slots = self.slots.lock();
        slots.retain(|slot| slot.strong_count() != 0);
        let mut shared = None;
        for slot in slots.iter().filter_map(Weak::upgrade) {
            if &*slot.table != table
                || &*slot.field != field
                || slot.dimensions != dimensions
                || slot.params != params
            {
                continue;
            }
            match &slot.scope {
                CacheScope::Session(owner) if owner == affinity => return slot,
                CacheScope::Committed => shared = Some(slot),
                _ => {}
            }
        }
        let shared = shared.unwrap_or_else(|| {
            let shared = Arc::new(HNSWGraphSlot {
                table: table.into(),
                field: field.into(),
                dimensions,
                params,
                scope: CacheScope::Committed,
                shared: None,
                local: RwLock::default(),
                published: RwLock::new(None),
            });
            if slots.len() < MAX_SLOTS {
                slots.push(Arc::downgrade(&shared));
            }
            shared
        });
        let slot = HNSWGraphSlot::context(shared, CacheScope::Session(affinity.clone()), None);
        if slots.len() < MAX_SLOTS {
            slots.push(Arc::downgrade(&slot));
        }
        slot
    }

    /// Retain scalar evidence from the invoking context and affected committed sources, without holding cache locks over I/O.
    pub(crate) fn prepare_commit(
        &self,
        affinity: &StorageSessionAffinity,
        capture: impl FnOnce() -> Result<NativeSnapshot>,
    ) -> Result<Option<PendingGraphCommit>> {
        let slots: [Weak<HNSWGraphSlot>; MAX_SLOTS] = {
            let slots = self.slots.lock();
            if slots.is_empty() {
                return Ok(None);
            }
            std::array::from_fn(|index| slots.get(index).cloned().unwrap_or_default())
        };
        let owners = std::array::from_fn(|index| {
            let slot = slots[index].upgrade()?;
            if !slot.belongs_to(affinity) {
                return None;
            }
            slot.native_identity().map(|identity| identity.owner())
        });
        if owners.iter().all(Option::is_none) {
            return Ok(None);
        }
        let snapshot = capture()?;
        if snapshot.view.private_revision().is_none() {
            return Ok(None);
        }
        let affected = affected::slots(&snapshot, &owners)?;
        let mut candidates = BudgetedVec::new(snapshot.control.memory());
        for (_, weak) in slots
            .iter()
            .enumerate()
            .filter(|(index, _)| affected[*index])
        {
            let Some(slot) = weak.upgrade() else {
                continue;
            };
            snapshot.control.check()?;
            let Some(identity) = slot.native_identity() else {
                continue;
            };
            let visible = identity_for(
                &snapshot,
                snapshot.table_owner(&slot.table)?,
                &slot.table,
                &slot.field,
                NATIVE_GRAPH_FAMILIES,
            )?;
            if visible.as_ref() == Some(&identity) {
                candidates.push(PendingGraph {
                    slot: Arc::downgrade(&slot),
                    identity,
                })?;
            }
        }
        Ok((!candidates.is_empty()).then_some(PendingGraphCommit {
            history: snapshot.history,
            base: snapshot.view.sequence(),
            candidates,
        }))
    }
}

struct PendingGraph {
    slot: Weak<HNSWGraphSlot>,
    identity: VectorIdentity,
}

pub(crate) struct PendingGraphCommit {
    history: DatabaseId,
    base: CommitSequence,
    candidates: BudgetedVec<PendingGraph>,
}

impl PendingGraphCommit {
    pub(crate) fn publish(
        self,
        publication: RecordCommitPublication,
        snapshot: &NativeSnapshot,
    ) -> Result<()> {
        let sequence = publication.receipt.sequence;
        if snapshot.history != self.history
            || snapshot.view.sequence() != sequence
            || !publication.follows_logical_snapshot(self.history, self.base)
        {
            return Ok(());
        }
        for candidate in self.candidates.iter() {
            let Some(slot) = candidate.slot.upgrade() else {
                continue;
            };
            let Some(visible) = identity_for(
                snapshot,
                snapshot.table_owner(&slot.table)?,
                &slot.table,
                &slot.field,
                NATIVE_GRAPH_FAMILIES,
            )?
            else {
                continue;
            };
            slot.promote(&candidate.identity, visible, sequence);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
