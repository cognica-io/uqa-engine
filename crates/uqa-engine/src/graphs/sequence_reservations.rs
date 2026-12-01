//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Memory graph DDL and entity rows are transactional. AGE sequence allocations advance in the live graph and in each rollback boundary that owns the same sequence.

use crate::state::{CatalogGeneration, DurableCatalogState};
use crate::EngineSnapshotData;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use uqa_graph::{
    GraphSequence, GraphSequenceReservations, GraphStoreError, GraphStoreHandle, GraphStoreResult,
};
use uqa_sql::catalog::graph_oids::GraphCatalogOids;

pub(super) struct GraphWriteCandidate {
    store: GraphStoreHandle,
    // Strong ownership ends with the operation. A writer cloned by a host callback cannot change the engine's sequence afterwards.
    reservations: Option<Arc<dyn GraphSequenceReservations>>,
}

impl GraphWriteCandidate {
    pub(super) fn new(store: GraphStoreHandle) -> Self {
        Self {
            store,
            reservations: None,
        }
    }

    pub(super) fn bind(
        &mut self,
        live: Arc<DurableCatalogState>,
        originals: Vec<Arc<EngineSnapshotData>>,
    ) {
        if let GraphStoreHandle::Memory(store) = &mut self.store {
            let reservations: Arc<dyn GraphSequenceReservations> =
                Arc::new(MemoryReservations { live, originals });
            store.bind_sequence_reservations(Some(Arc::downgrade(&reservations)));
            self.reservations = Some(reservations);
        }
    }

    pub(super) fn finish(mut self) -> GraphStoreHandle {
        if let GraphStoreHandle::Memory(store) = &mut self.store {
            store.bind_sequence_reservations(None);
        }
        self.store.without_serializable_read()
    }
}

impl Deref for GraphWriteCandidate {
    type Target = GraphStoreHandle;
    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl DerefMut for GraphWriteCandidate {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.store
    }
}

struct MemoryReservations {
    live: Arc<DurableCatalogState>,
    originals: Vec<Arc<EngineSnapshotData>>,
}

fn original_name<'a>(
    original: &'a EngineSnapshotData,
    name: &'a str,
    sequence: GraphSequence<'_>,
    identity: Option<(u32, Option<u32>)>,
) -> Option<&'a str> {
    let oids = &original.durable.graph_catalog_oids;
    if oids
        .get(name)
        .map(|graph| sequence_identity(graph, sequence))
        == identity
        && original.durable.graphs.contains_key(name)
    {
        return Some(name);
    }
    let identity = identity?;
    oids.iter()
        .find(|(_, graph)| sequence_identity(graph, sequence) == identity)
        .map(|(name, _)| name.as_str())
}

fn sequence_identity(graph: &GraphCatalogOids, sequence: GraphSequence<'_>) -> (u32, Option<u32>) {
    let oid = match sequence {
        GraphSequence::LabelIds => Some(graph.label_sequence),
        GraphSequence::EntityIds { label_id, .. } => {
            graph.labels.get(&label_id).map(|row| row.sequence)
        }
    };
    (graph.namespace, oid)
}

impl GraphSequenceReservations for MemoryReservations {
    fn reserve(
        &self,
        graph: &str,
        sequence: GraphSequence<'_>,
        minimum: u64,
    ) -> GraphStoreResult<u64> {
        let identity = self
            .live
            .graph_catalog_oids
            .read()
            .get(graph)
            .map(|row| sequence_identity(row, sequence));
        let mut live = self.live.graphs.write();
        let mut position = minimum.max(
            live.next_sequence_position(graph, sequence)
                .unwrap_or(minimum),
        );
        let mut originals = Vec::new();
        for original in &self.originals {
            if let (Some(cell), Some(name)) = (
                original.memory_graphs(),
                original_name(original, graph, sequence, identity),
            ) {
                let root = cell.snapshot();
                if let Some(next) = root.next_sequence_position(name, sequence) {
                    position = position.max(next);
                    originals.push((cell, root, name));
                }
            }
        }
        if let GraphSequence::EntityIds { label_id, .. } = sequence {
            uqa_graph::make_graphid(label_id, position)?;
        }
        let next = position.checked_add(1).ok_or_else(|| {
            GraphStoreError::IdExhausted("graph label reservation overflow".into())
        })?;
        // Admit all graph paths before changing any value. Capture cells preserve already selected cuts when publishing the new originals.
        let successor = live.with_sequence_position(graph, sequence, next)?;
        let mut updates = Vec::with_capacity(originals.len());
        for (cell, root, name) in originals {
            if let Some(updated) = root.with_sequence_position(name, sequence, next)? {
                updates.push((cell, CatalogGeneration::new(updated)));
            }
        }
        for (cell, updated) in updates {
            cell.restore(&updated);
        }
        if let Some(updated) = successor {
            *live = updated;
        }
        Ok(position)
    }
}
