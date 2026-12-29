//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable entity reservations are shared by every graph using the same physical identity space. Label definitions remain transactional.

use std::num::NonZeroU64;

use crate::memory_store::Registry;
use uqa_storage::catalog::graph_identifiers::{GraphIdentifierNamespace, GraphSequenceKey};
use uqa_storage::mvcc::{IdentifierAllocator, IdentifierRequest};
use uqa_storage::{GraphEntityFilter, GraphEntityKind};

use crate::memory_store::MAX_GRAPHID_SEQUENCE as MAX_SEQUENCE;
use crate::{
    graphid_label_id, graphid_sequence, GraphLabelRegistry, GraphStoreError, GraphStoreResult,
    LabelKind, GRAPHID_LABEL_SHIFT,
};

use super::{PersistentGraphStore, ID_PAGE_SIZE};

mod registry;

/// A database-local physical graph namespace. Catalog graphs share one namespace; standalone families use their canonical provider scope. A transactional clear selects a new generation.
pub struct GraphIdentifierScope<'a> {
    allocator: &'a dyn IdentifierAllocator,
    namespace: GraphIdentifierNamespace,
}

pub fn decode_identifier_generation(value: Option<&str>) -> GraphStoreResult<[u8; 16]> {
    value.map_or(Ok([0; 16]), |value| {
        serde_json::from_str(value)
            .map_err(|error| GraphStoreError::CorruptGraph(error.to_string()))
    })
}

impl<'a> GraphIdentifierScope<'a> {
    pub(super) fn namespace(&self) -> GraphIdentifierNamespace {
        self.namespace
    }
    pub fn catalog(allocator: &'a dyn IdentifierAllocator, generation: [u8; 16]) -> Self {
        Self::new(allocator, None, generation)
    }

    pub fn standalone(
        allocator: &'a dyn IdentifierAllocator,
        scope: &str,
        generation: [u8; 16],
    ) -> Self {
        Self::new(allocator, Some(scope), generation)
    }

    fn new(
        allocator: &'a dyn IdentifierAllocator,
        scope: Option<&str>,
        generation: [u8; 16],
    ) -> Self {
        Self {
            allocator,
            namespace: GraphIdentifierNamespace::new(scope, generation),
        }
    }

    fn legacy_graph_identity(&self, graph: &str) -> [u8; 16] {
        self.namespace.legacy_graph_identity(graph)
    }

    fn watermark(&self, key: &[u8]) -> GraphStoreResult<Option<u64>> {
        Ok(self.allocator.identifier_watermark(key)?)
    }

    fn observe(&self, key: &[u8], value: u64) -> GraphStoreResult<()> {
        if self.watermark(key)?.is_none_or(|current| current < value) {
            self.allocator
                .allocate_identifiers(key, IdentifierRequest::Observe(value))?;
        }
        Ok(())
    }

    fn reserve(&self, key: &[u8], minimum: u64, maximum: u64) -> GraphStoreResult<u64> {
        if minimum > maximum {
            return Err(GraphStoreError::IdExhausted(
                "graph identifier space is exhausted".into(),
            ));
        }
        Ok(self
            .allocator
            .allocate_identifiers(
                key,
                IdentifierRequest::Reserve {
                    minimum,
                    maximum,
                    count: NonZeroU64::MIN,
                },
            )?
            .watermark())
    }

    fn entity_key(&self, kind: GraphEntityKind, prefix: u32) -> [u8; 78] {
        self.namespace.entity_key(kind, prefix)
    }

    fn hint_key(&self, kind: GraphEntityKind) -> [u8; 78] {
        self.namespace.hint_key(kind)
    }

    fn sequence_key(&self, registry: &impl Registry, label: u32) -> GraphSequenceKey {
        self.namespace.entry_key(
            registry.allocation_id(),
            label,
            registry.label_position(label),
        )
    }

    fn label_key(&self, graph: [u8; 16]) -> [u8; 78] {
        self.namespace.label_key(graph)
    }

    pub(super) fn restore_registry(
        &self,
        graph: &str,
        registry: &mut GraphLabelRegistry,
    ) -> GraphStoreResult<()> {
        crate::image_work::inline(self.restore_registry_with(
            graph,
            registry,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            &mut (),
        ))
    }
}

pub(super) fn entity_kind(kind: LabelKind) -> GraphEntityKind {
    match kind {
        LabelKind::Vertex => GraphEntityKind::Vertex,
        LabelKind::Edge => GraphEntityKind::Edge,
    }
}

impl PersistentGraphStore {
    /// Seed only an uninitialized physical prefix. Identity pages omit payloads and retain a fixed upper bound on workspace.
    fn prefix_floor(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        kind: GraphEntityKind,
        prefix: u32,
    ) -> GraphStoreResult<u64> {
        let observed = identifiers.watermark(&identifiers.entity_key(kind, prefix))?;
        if identifiers
            .watermark(&identifiers.namespace.entity_seed_key(kind, prefix))?
            .is_some()
        {
            return Ok(observed.unwrap_or(0));
        }
        let mut floor = self
            .storage
            .counter(kind)?
            .and_then(|next| next.checked_sub(1))
            .filter(|id| graphid_label_id(*id) == prefix)
            .map_or(0, graphid_sequence)
            .max(observed.unwrap_or(0));
        let mut after = (u64::from(prefix) << GRAPHID_LABEL_SHIFT).checked_sub(1);
        'pages: loop {
            let ids = self
                .storage
                .ids(GraphEntityFilter::new(kind, None), after, ID_PAGE_SIZE)?;
            if ids.is_empty() {
                break;
            }
            after = ids.last().copied();
            for id in ids {
                if graphid_label_id(id) != prefix {
                    break 'pages;
                }
                floor = floor.max(graphid_sequence(id));
            }
        }
        for graph in self.storage.graph_names()? {
            let registry = self.storage.registry(&graph)?;
            for label in registry.labels() {
                if label.id == prefix && entity_kind(label.kind) == kind {
                    floor = floor.max(label.last_sequence);
                }
            }
        }
        identifiers.observe(&identifiers.entity_key(kind, prefix), floor)?;
        identifiers.observe(&identifiers.namespace.entity_seed_key(kind, prefix), 1)?;
        Ok(floor)
    }

    pub(super) fn observe_durable_id(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        kind: GraphEntityKind,
        id: u64,
    ) -> GraphStoreResult<()> {
        let prefix = graphid_label_id(id);
        let floor = self.prefix_floor(identifiers, kind, prefix)?;
        identifiers.observe(
            &identifiers.entity_key(kind, prefix),
            floor.max(graphid_sequence(id)),
        )?;
        identifiers.observe(&identifiers.hint_key(kind), id)
    }

    pub(super) fn allocate_durable_counter(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        kind: GraphEntityKind,
    ) -> GraphStoreResult<u64> {
        let mut minimum = self.next_counter(kind)?;
        if let Some(last) = identifiers.watermark(&identifiers.hint_key(kind))? {
            minimum =
                minimum.max(last.checked_add(1).ok_or_else(|| {
                    GraphStoreError::IdExhausted("graph id counter overflow".into())
                })?);
        }
        loop {
            let prefix = graphid_label_id(minimum);
            let floor = self.prefix_floor(identifiers, kind, prefix)?;
            if floor > MAX_SEQUENCE {
                return Err(GraphStoreError::CorruptGraph(
                    "invalid graph entity allocation watermark".into(),
                ));
            }
            if floor == MAX_SEQUENCE {
                minimum = (u64::from(prefix) + 1) << GRAPHID_LABEL_SHIFT;
                if prefix == u32::from(u16::MAX) {
                    return Err(GraphStoreError::IdExhausted(
                        "graph id counter overflow".into(),
                    ));
                }
                continue;
            }
            let sequence = identifiers.reserve(
                &identifiers.entity_key(kind, prefix),
                graphid_sequence(minimum).max(floor + 1),
                MAX_SEQUENCE,
            )?;
            let id = (u64::from(prefix) << GRAPHID_LABEL_SHIFT) | sequence;
            if id == u64::MAX {
                return Err(GraphStoreError::IdExhausted(
                    "graph id counter overflow".into(),
                ));
            }
            identifiers.observe(&identifiers.hint_key(kind), id)?;
            return Ok(id);
        }
    }

    fn reserve_physical_entry(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        kind: GraphEntityKind,
        label: u32,
        minimum: u64,
    ) -> GraphStoreResult<u64> {
        let floor = self.prefix_floor(identifiers, kind, label)?;
        let next = floor
            .checked_add(1)
            .ok_or_else(|| GraphStoreError::IdExhausted("graph sequence overflow".into()))?;
        let sequence = identifiers.reserve(
            &identifiers.entity_key(kind, label),
            minimum.max(next),
            MAX_SEQUENCE,
        )?;
        let id = crate::make_graphid(label, sequence)?;
        identifiers.observe(&identifiers.hint_key(kind), id)?;
        Ok(id)
    }

    pub(super) fn append_version(
        &self,
        graph: &str,
        registry: &GraphLabelRegistry,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<()> {
        if self.relation.as_deref() != Some(graph) {
            return Ok(());
        }
        let Some(index) = self.graph_addresses(kind) else {
            return Ok(());
        };
        let Some(identifiers) = self.storage.identifiers()? else {
            return Ok(());
        };
        let key = identifiers
            .namespace
            .version_key(kind, registry.allocation_id());
        // Metadata from a restored snapshot can predate a local allocator.
        // Concurrent writers reserve independent positions before publication.
        let minimum = if identifiers.watermark(&key)?.is_some() {
            1
        } else {
            index.last_version()?.checked_add(1).ok_or_else(|| {
                GraphStoreError::IdExhausted("graph row version space is exhausted".into())
            })?
        };
        let version = NonZeroU64::new(identifiers.reserve(&key, minimum, u64::MAX)?);
        self.storage.update_addresses(graph, kind, &mut |index| {
            index.set_version(logical, version)
        })
    }

    /// The Engine can supply an ID directly or use the label allocator.
    /// A raw store retains shared memberships. A named handle must distinguish
    /// an occupied key from the same public ID in its own label relation.
    pub(super) fn write_address(
        &self,
        graph: &str,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<u64> {
        if !crate::memory_store::LABEL_IDS.contains(&graphid_label_id(logical)) {
            return Ok(logical);
        }
        let Some(index) = self.graph_addresses(kind) else {
            return Ok(logical);
        };
        if let Some(physical) = index.physical(logical)? {
            return Ok(physical);
        }
        if index.logical(logical)? == logical {
            let owners = self.storage.memberships(kind, logical)?;
            if owners.is_empty() || owners.iter().any(|owner| owner == graph) {
                return Ok(logical);
            }
        }
        let identifiers = self.storage.identifiers()?.ok_or_else(|| {
            GraphStoreError::Storage("graph address allocator unavailable".into())
        })?;
        self.reserve_address(&identifiers, graph, kind, logical)
    }

    fn reserve_address(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        graph: &str,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<u64> {
        let physical = self.reserve_physical_entry(
            identifiers,
            kind,
            graphid_label_id(logical),
            graphid_sequence(logical),
        )?;
        if logical != physical {
            self.storage
                .update_addresses(graph, kind, &mut |index| index.insert(logical, physical))?;
        }
        Ok(physical)
    }

    pub(super) fn allocate_durable_label<E: From<GraphStoreError>>(
        &self,
        identifiers: &GraphIdentifierScope<'_>,
        registry: &GraphLabelRegistry,
        graph: &str,
        label: u32,
        kind: LabelKind,
        resolve: impl FnOnce(u64) -> Result<u64, E>,
    ) -> Result<u64, E> {
        let kind = entity_kind(kind);
        let minimum = registry
            .sequences
            .get(&label)
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| GraphStoreError::IdExhausted("graph sequence overflow".into()))?;
        let entry = identifiers.sequence_key(registry, label);
        if self.relation.as_deref() == Some(graph) && self.storage.address_catalog(graph).is_some()
        {
            let sequence = identifiers.reserve(entry.as_ref(), minimum, MAX_SEQUENCE)?;
            let logical = resolve(crate::make_graphid(label, sequence)?)?;
            let prefix = graphid_label_id(logical);
            if let Some(index) = self.graph_addresses(kind) {
                if index
                    .physical(logical)
                    .map_err(GraphStoreError::from)?
                    .is_some()
                {
                    return Ok(logical);
                }
            }
            // A dropped label can leave incident edges behind. Its successor
            // reuses the same endpoint when its independent sequence reaches it.
            if kind == GraphEntityKind::Vertex
                && registry.dropped_label_ids.contains(&prefix)
                && self.retained_endpoint(graph, logical)?
            {
                return Ok(logical);
            }
            self.reserve_address(identifiers, graph, kind, logical)?;
            Ok(logical)
        } else {
            let id = self.reserve_physical_entry(identifiers, kind, label, minimum)?;
            identifiers.observe(entry.as_ref(), graphid_sequence(id))?;
            resolve(id)
        }
    }

    fn retained_endpoint(&self, graph: &str, id: u64) -> GraphStoreResult<bool> {
        if let Some(index) = self.graph_addresses(GraphEntityKind::Vertex) {
            if index.logical(id)? != id {
                return Ok(false);
            }
        }
        for outgoing in [true, false] {
            let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
            if outgoing {
                filter.source = Some(id);
            } else {
                filter.target = Some(id);
            }
            if !self.storage.ids(filter, None, 1)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn label_reservation(
        &self,
        allocation_id: [u8; 16],
    ) -> GraphStoreResult<impl FnMut(u64) -> GraphStoreResult<u64> + '_> {
        let identifiers = self.storage.identifiers()?;
        Ok(move |minimum| match &identifiers {
            Some(scope) => scope.reserve(&scope.label_key(allocation_id), minimum, u64::MAX - 1),
            None => Ok(minimum),
        })
    }

    pub(super) fn resolve_label(
        &self,
        registry: &mut GraphLabelRegistry,
        label: &str,
        kind: LabelKind,
    ) -> GraphStoreResult<u32> {
        registry.label_id_with(label, kind, self.label_reservation(registry.allocation_id)?)
    }

    pub(super) fn save_registry(
        &self,
        graph: &str,
        registry: &GraphLabelRegistry,
    ) -> GraphStoreResult<()> {
        if let Some(identifiers) = self.storage.identifiers()? {
            for label in registry.labels() {
                if label.last_sequence != 0 {
                    let kind = entity_kind(label.kind);
                    identifiers.observe(
                        identifiers.sequence_key(registry, label.id).as_ref(),
                        label.last_sequence,
                    )?;
                    let id = crate::make_graphid(label.id, label.last_sequence)?;
                    self.observe_durable_id(&identifiers, kind, id)?;
                }
            }
            identifiers.observe(
                &identifiers.label_key(registry.allocation_id),
                registry.next_label_id.saturating_sub(1),
            )?;
            let previous = self.storage.registry(graph)?;
            let previous_identity = if previous.allocation_id == [0; 16] {
                identifiers.legacy_graph_identity(graph)
            } else {
                previous.allocation_id
            };
            if previous_identity == registry.allocation_id
                && previous.labels == registry.labels
                && previous.label_positions == registry.label_positions
                && previous.kinds == registry.kinds
                && previous.default_graphs == registry.default_graphs
                && previous.dropped_label_ids == registry.dropped_label_ids
            {
                return Ok(());
            }
        }
        self.storage.save_registry(graph, registry)
    }
}
