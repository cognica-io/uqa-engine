//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared relation identity used by durable catalog records.

pub use uqa_core::RelationIdentity;

/// Independent positions of the relation and attribute heaps in one catalog snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelationCatalogPositions<T = Option<crate::TupleLocation>> {
    pub relation: T,
    pub attribute: T,
}
