//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep graphid conversion above the storage snapshot and its write overlay.
//! Membership, adjacency, guards and serializable observations all operate on
//! physical entities. Only a catalog handle selected for a named graph projects
//! those identities into its SQL label relations.

use super::{
    CatalogFacade, Edge, GraphEntityFilter, GraphEntityKind, GraphStoreResult,
    PersistentGraphStore, Vertex, ID_PAGE_SIZE,
};
use std::collections::BTreeSet;
use uqa_storage::catalog::graph_addresses::GraphAddresses;

/// Refill only a consumed input page. Its cursor belongs to that input,
/// so a sparse match in one index never restarts a scan in the other.
fn candidates<T: Copy>(
    mut after: Option<u64>,
    size: usize,
    mut fetch: impl FnMut(Option<u64>, usize) -> GraphStoreResult<Vec<T>>,
    key: impl Fn(T) -> u64,
) -> impl FnMut() -> GraphStoreResult<Option<T>> {
    let mut rows = Vec::new().into_iter();
    let mut exhausted = false;
    move || {
        if rows.len() == 0 && !exhausted {
            let page = fetch(after, size)?;
            exhausted = page.len() < size;
            after = page.last().copied().map(&key);
            rows = page.into_iter();
        }
        Ok(rows.next())
    }
}

impl PersistentGraphStore {
    pub(super) fn graph_addresses(&self, kind: GraphEntityKind) -> Option<GraphAddresses<'_>> {
        let graph = self.relation.as_deref()?;
        Some(GraphAddresses::new(
            self.storage.address_catalog(graph)?,
            graph,
            kind,
        ))
    }

    pub(super) fn physical_id(&self, kind: GraphEntityKind, logical: u64) -> GraphStoreResult<u64> {
        self.observe_address(kind, logical)?;
        Ok(match self.graph_addresses(kind) {
            Some(index) => index.physical(logical)?.unwrap_or(logical),
            None => logical,
        })
    }
    // An unmapped public ID can equal a different entity's storage key.
    // Only the forward mapping owns that key. A physical handle leaves the
    // shared namespace intact, including records with multiple memberships.
    pub(super) fn relation_address(
        &self,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<Option<u64>> {
        let Some(index) = self.graph_addresses(kind) else {
            return Ok(Some(logical));
        };
        if let Some(physical) = index.physical(logical)? {
            return Ok(Some(physical));
        }
        Ok((index.logical(logical)? == logical).then_some(logical))
    }

    pub(super) fn member_address(
        &self,
        kind: GraphEntityKind,
        logical: u64,
        graph: &str,
    ) -> GraphStoreResult<Option<u64>> {
        let Some(physical) = self.relation_address(kind, logical)? else {
            return Ok(None);
        };
        Ok(self
            .storage
            .has_membership(kind, physical, graph)?
            .then_some(physical))
    }

    fn selected_address(
        &self,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<Option<u64>> {
        match self.relation.as_deref() {
            Some(graph) => self.member_address(kind, logical, graph),
            None => Ok(Some(logical)),
        }
    }

    pub(super) fn selected_memberships(
        &self,
        kind: GraphEntityKind,
        logical: u64,
    ) -> GraphStoreResult<BTreeSet<String>> {
        self.observe_membership(kind, logical, None)?;
        let Some(physical) = self.selected_address(kind, logical)? else {
            return Ok(BTreeSet::new());
        };
        Ok(self
            .storage
            .memberships(kind, physical)?
            .into_iter()
            .collect())
    }

    pub(super) fn physical_filter<'a>(
        &'a self,
        mut filter: GraphEntityFilter<'a>,
    ) -> GraphStoreResult<GraphEntityFilter<'a>> {
        filter.graph = filter.graph.or(self.relation.as_deref());
        let vertex = |id| self.physical_id(GraphEntityKind::Vertex, id);
        filter.source = filter.source.map(vertex).transpose()?;
        filter.target = filter.target.map(vertex).transpose()?;
        Ok(filter)
    }
    pub(super) fn selected_vertex(&self, logical: u64) -> GraphStoreResult<Option<Vertex>> {
        let Some(physical) = self.selected_address(GraphEntityKind::Vertex, logical)? else {
            return Ok(None);
        };
        let mut vertex = self.storage.vertex(physical)?;
        if let Some(vertex) = &mut vertex {
            vertex.vertex_id = logical;
        }
        Ok(vertex)
    }
    pub(super) fn selected_edge(&self, logical: u64) -> GraphStoreResult<Option<Edge>> {
        let Some(physical) = self.selected_address(GraphEntityKind::Edge, logical)? else {
            return Ok(None);
        };
        let Some(mut edge) = self.storage.edge(physical)? else {
            return Ok(None);
        };
        edge.edge_id = logical;
        if let Some(index) = self.graph_addresses(GraphEntityKind::Vertex) {
            edge.source_id = index.logical(edge.source_id)?;
            edge.target_id = index.logical(edge.target_id)?;
        }
        Ok(Some(edge))
    }
    pub(super) fn selected_ids(
        &self,
        filter: GraphEntityFilter<'_>,
        after: Option<u64>,
        limit: usize,
    ) -> GraphStoreResult<Vec<u64>> {
        let filter = self.physical_filter(filter)?;
        let Some(index) = self.graph_addresses(filter.kind) else {
            return self.storage.ids(filter, after, limit);
        };
        uqa_storage::catalog::validate_graph_page(limit)?;
        if index.displacements(None, 1)?.is_empty() {
            return self.storage.ids(filter, after, limit);
        }
        // Direct physical IDs and forward mappings are individually sorted
        // by public ID. A mapped physical key never denotes a direct row.
        let size = limit.min(ID_PAGE_SIZE);
        let mut direct = candidates(
            after,
            size,
            |cursor, n| self.storage.ids(filter, cursor, n),
            |id| id,
        );
        let mut mapped = candidates(
            after,
            size,
            |cursor, n| Ok(index.displacements(cursor, n)?),
            |(id, _)| id,
        );
        let mut physical = direct()?;
        let mut pair = mapped()?;
        let mut next = Vec::new();
        loop {
            if let Some((id, stored)) = pair.filter(|(id, _)| physical.is_none_or(|p| *id <= p)) {
                if self.storage.matches(filter, stored)? {
                    next.push(id);
                }
                if next.len() == limit {
                    break;
                }
                pair = mapped()?;
            } else if let Some(id) = physical {
                if index.logical(id)? == id {
                    next.push(id);
                }
                if next.len() == limit {
                    break;
                }
                physical = direct()?;
            } else {
                break;
            }
        }
        Ok(next)
    }
    pub(super) fn transfer_addresses(&self, graph: &str, to: Option<&str>) -> GraphStoreResult<()> {
        if self.storage.address_catalog(graph).is_some() {
            for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
                self.storage
                    .update_addresses(graph, kind, &mut |index| index.remove_or_rename(to))?;
            }
        }
        Ok(())
    }

    /// A detached reader needs the same physical IDs as the transaction
    /// overlay. Copy only the address records and expose a raw page reader.
    pub fn physical_snapshot(&self, target: &dyn CatalogFacade) -> GraphStoreResult<Self> {
        for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
            if let Some(addresses) = self.graph_addresses(kind) {
                addresses.copy_to(target)?;
            }
        }
        let mut snapshot = self.clone();
        snapshot.relation = None;
        Ok(snapshot)
    }
}
