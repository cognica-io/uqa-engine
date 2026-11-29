//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native payload owners can publish weak aliases without extending another session's lease.

use std::ops::Deref;
use std::sync::{Arc, Weak};

use uqa_core::memory::Budgeted;
use uqa_storage::hnsw_index::HNSWIndex;
use uqa_storage::mvcc::CommitSequence;
use uqa_storage::ReadOnlySnapshot;

use super::{native::GraphIdentity, CachedGraph, GraphIdentity as CacheIdentity};
use crate::Result;

#[derive(Clone)]
pub(super) enum GraphData {
    Physical(ReadOnlySnapshot<HNSWIndex>),
    Native(Arc<ReadOnlySnapshot<HNSWIndex>>),
}

impl GraphData {
    pub(super) fn native(graph: Budgeted<HNSWIndex>) -> Result<Self> {
        let mut pending = graph.into_parts();
        pending.1.grow(size_of::<ReadOnlySnapshot<HNSWIndex>>())?;
        let graph = ReadOnlySnapshot::from_budgeted(Budgeted::new(pending.0, pending.1))?;
        Ok(Self::Native(Arc::new(graph)))
    }

    pub(super) fn reader(&self) -> ReadOnlySnapshot<HNSWIndex> {
        self.deref().clone()
    }
}

impl Deref for GraphData {
    type Target = ReadOnlySnapshot<HNSWIndex>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Physical(graph) => graph,
            Self::Native(graph) => graph,
        }
    }
}

pub(super) struct CommittedGraph {
    revision: u64,
    identity: GraphIdentity,
    pub(super) boundary: CommitSequence,
    graph: Weak<ReadOnlySnapshot<HNSWIndex>>,
}

impl CommittedGraph {
    pub(super) fn from_cached(cached: &CachedGraph) -> Option<Self> {
        let (CacheIdentity::Native(identity), GraphData::Native(graph)) =
            (&cached.identity, &cached.graph)
        else {
            return None;
        };
        Some(Self {
            revision: cached.revision,
            identity: identity.clone(),
            boundary: cached.native_boundary?,
            graph: Arc::downgrade(graph),
        })
    }

    pub(super) fn upgrade(&self) -> Option<CachedGraph> {
        Some(CachedGraph {
            revision: self.revision,
            identity: CacheIdentity::Native(self.identity.clone()),
            graph: GraphData::Native(self.graph.upgrade()?),
            native_boundary: Some(self.boundary),
        })
    }

    pub(super) fn identity(&self) -> Option<GraphIdentity> {
        (self.graph.strong_count() != 0).then(|| self.identity.clone())
    }

    pub(super) fn promote(
        &mut self,
        expected: &GraphIdentity,
        visible: GraphIdentity,
        boundary: CommitSequence,
    ) {
        if &self.identity == expected {
            self.identity = visible;
            self.boundary = boundary;
        }
    }
}
