//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Provider-owned weak graph slots and exact native commit transition evidence.

use std::ops::Deref;
use std::sync::{Arc, Weak};

use parking_lot::{Mutex, RwLock};
use uqa_core::memory::BudgetedVec;
use uqa_storage::mvcc::CommitSequence;
use uqa_storage::vector_index::HNSWIndexParams;

use super::{CachedGraph, GraphIdentity, NATIVE_GRAPH_FAMILIES};
use crate::mvcc::native::NativeSnapshot;
use crate::vector_index::native::identity::{identity_for, VectorIdentity};
use crate::Result;

// Only weak, fixed-size entries remain in the provider. Names and graph payloads retire with the last invoking handle; a full registry does not prevent independent indexes from operating.
const MAX_SLOTS: usize = 256;

#[derive(Default)]
pub(crate) struct HNSWGraphRegistry {
    slots: Mutex<Vec<Weak<HNSWGraphSlot>>>,
}

pub(in crate::vector_index) struct HNSWGraphSlot {
    table: Box<str>,
    field: Box<str>,
    dimensions: u32,
    params: HNSWIndexParams,
    graph: RwLock<Option<CachedGraph>>,
}

impl Deref for HNSWGraphSlot {
    type Target = RwLock<Option<CachedGraph>>;

    fn deref(&self) -> &Self::Target {
        &self.graph
    }
}

impl HNSWGraphRegistry {
    pub(in crate::vector_index) fn slot(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        params: HNSWIndexParams,
    ) -> Arc<HNSWGraphSlot> {
        let mut slots = self.slots.lock();
        slots.retain(|slot| slot.strong_count() != 0);
        for slot in slots.iter().filter_map(Weak::upgrade) {
            if &*slot.table == table
                && &*slot.field == field
                && slot.dimensions == dimensions
                && slot.params == params
            {
                return slot;
            }
        }
        let slot = Arc::new(HNSWGraphSlot {
            table: table.into(),
            field: field.into(),
            dimensions,
            params,
            graph: RwLock::new(None),
        });
        if slots.len() < MAX_SLOTS {
            slots.push(Arc::downgrade(&slot));
        }
        slot
    }

    /// Capture only exact cache identities from the final staged view while the invoking session is serialized. No graph or private record snapshot survives this preparation.
    pub(crate) fn prepare_commit(
        &self,
        capture: impl FnOnce() -> Result<NativeSnapshot>,
    ) -> Result<Option<PendingGraphCommit>> {
        let slots = self.slots.lock();
        if !slots.iter().filter_map(Weak::upgrade).any(|slot| {
            matches!(
                slot.graph.read().as_ref(),
                Some(CachedGraph {
                    identity: GraphIdentity::Native(_),
                    ..
                })
            )
        }) {
            return Ok(None);
        }
        let snapshot = capture()?;
        let mut candidates = BudgetedVec::new(snapshot.control.memory());
        for slot in slots.iter().filter_map(Weak::upgrade) {
            snapshot.control.check()?;
            let cached = slot.graph.read();
            let Some(CachedGraph {
                identity: GraphIdentity::Native(identity),
                ..
            }) = cached.as_ref()
            else {
                continue;
            };
            let visible = identity_for(
                &snapshot,
                snapshot.table_owner(&slot.table)?,
                &slot.table,
                &slot.field,
                NATIVE_GRAPH_FAMILIES,
            )?;
            if visible.as_ref() == Some(identity) {
                candidates.push(PendingGraph {
                    slot: Arc::downgrade(&slot),
                    identity: identity.clone(),
                })?;
            }
        }
        Ok((!candidates.is_empty()).then_some(PendingGraphCommit {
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
    base: CommitSequence,
    candidates: BudgetedVec<PendingGraph>,
}

impl PendingGraphCommit {
    pub(crate) fn publish(self, sequence: CommitSequence, snapshot: &NativeSnapshot) -> Result<()> {
        if self.base.successor().ok() != Some(sequence) || snapshot.view.sequence() != sequence {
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
            let mut cached = slot.graph.write();
            if let Some(CachedGraph {
                identity: GraphIdentity::Native(identity),
                ..
            }) = cached.as_mut()
            {
                // A concurrent reader may have replaced this slot while the physical commit ran. Only the certified generation can cross this boundary.
                if identity == &candidate.identity {
                    *identity = visible;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_registry_bounds_weak_entries_and_retires_dead_slot_names() {
        let registry = HNSWGraphRegistry::default();
        let handles: Vec<_> = (0..MAX_SLOTS)
            .map(|id| {
                registry.slot(
                    "docs",
                    &format!("field_{id}"),
                    2,
                    HNSWIndexParams::default(),
                )
            })
            .collect();
        assert_eq!(registry.slots.lock().len(), MAX_SLOTS);
        let overflow = registry.slot("docs", "overflow", 2, HNSWIndexParams::default());
        assert_eq!(registry.slots.lock().len(), MAX_SLOTS);
        let same = registry.slot("docs", "field_0", 2, HNSWIndexParams::default());
        assert!(Arc::ptr_eq(&same, &handles[0]));
        drop((handles, same));
        let replacement = registry.slot("docs", "replacement", 2, HNSWIndexParams::default());
        assert_eq!(registry.slots.lock().len(), 1);
        drop((overflow, replacement));
        assert!(registry
            .slots
            .lock()
            .iter()
            .all(|slot| slot.upgrade().is_none()));
    }
}
#[test]
fn inactive_graph_slots_do_not_request_native_snapshots() {
    let registry = HNSWGraphRegistry::default();
    assert!(registry
        .prepare_commit(|| panic!("empty registry must not capture"))
        .unwrap()
        .is_none());
    let slot = registry.slot("docs", "embedding", 2, HNSWIndexParams::default());
    assert!(registry
        .prepare_commit(|| panic!("empty graph must not capture"))
        .unwrap()
        .is_none());
    drop(slot);
    assert!(registry
        .prepare_commit(|| panic!("dead slot must not capture"))
        .unwrap()
        .is_none());
}
