//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQLite-backed HNSW index with visibility-certified immutable graph generations.

use std::sync::Arc;

use super::{ManagedConnection, SQLiteResult, SQLiteVectorIndex};
use crate::mvcc::native::NativeRecordFamily as Family;
use uqa_storage::read_control::StorageReadControl;
use uqa_storage::vector_index::HNSWIndexParams;

mod encoding;
mod generation;
mod lifecycle;
mod loading;
mod mutation;
mod native;
mod persistence;
mod registry;
mod search;
mod writing;

use generation::GraphData;
pub(crate) use native::NativeHNSWRecords;
pub(crate) use registry::HNSWGraphRegistry;
pub(super) use registry::HNSWGraphSlot;

const NATIVE_GRAPH_FAMILIES: &[Family] = &[
    Family::Vectors,
    Family::HNSWIndexes,
    Family::HNSWNodes,
    Family::HNSWEdges,
];

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct SQLiteHNSWIndex {
    pub(super) persistent: SQLiteVectorIndex,
    pub(super) params: HNSWIndexParams,
    pub(super) graph: Arc<HNSWGraphSlot>,
    pub(super) require_persisted_graph: bool,
    pub(super) physical_control: StorageReadControl,
}

#[derive(Clone)]
pub(super) struct CachedGraph {
    pub(super) revision: u64,
    pub(super) identity: GraphIdentity,
    graph: GraphData,
    pub(super) native_boundary: Option<uqa_storage::mvcc::CommitSequence>,
}

#[derive(Clone)]
pub(super) enum GraphIdentity {
    Physical(crate::connection::SnapshotIdentity),
    Native(native::GraphIdentity),
}

impl SQLiteHNSWIndex {
    pub fn new(
        conn: ManagedConnection,
        table: impl Into<String>,
        field: impl Into<String>,
        dimensions: u32,
    ) -> Self {
        Self::with_params(conn, table, field, dimensions, HNSWIndexParams::default())
    }

    pub fn with_params(
        conn: ManagedConnection,
        table: impl Into<String>,
        field: impl Into<String>,
        dimensions: u32,
        params: HNSWIndexParams,
    ) -> Self {
        let persistent = SQLiteVectorIndex::new(conn, table, field, dimensions);
        let graph = persistent.conn.hnsw_graphs().slot(
            &persistent.conn.hnsw_cache_affinity(),
            &persistent.table,
            &persistent.field,
            dimensions,
            params,
        );
        Self {
            persistent,
            params,
            graph,
            require_persisted_graph: false,
            physical_control: StorageReadControl::with_limit(
                uqa_storage::mvcc::VersionedSessionOptions::default().retained_bytes,
            ),
        }
    }

    pub fn open_existing(
        conn: ManagedConnection,
        table: impl Into<String>,
        field: impl Into<String>,
        dimensions: u32,
        params: HNSWIndexParams,
    ) -> Self {
        let mut index = Self::with_params(conn, table, field, dimensions, params);
        index.require_persisted_graph = true;
        index
    }

    pub fn drop_metadata(conn: &ManagedConnection, table: &str, field: &str) -> SQLiteResult<()> {
        writing::drop_metadata(conn, table, field)
    }
}
