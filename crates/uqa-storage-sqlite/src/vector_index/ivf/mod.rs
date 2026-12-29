//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `SQLite` IVF index split into lifecycle, training, mutation, persistence,
//! and search responsibilities.

use super::SQLiteVectorIndex;
use uqa_storage::vector_index::IVFIndexParams;

mod background;
mod lifecycle;
mod loading;
mod metadata;
mod mutation;
mod native;
pub(crate) use native::NativeIVFRecords;
mod search;
mod training;
mod writing;

#[derive(Clone)]
pub struct SQLiteIVFIndex {
    pub(super) persistent: SQLiteVectorIndex,
    pub(super) params: IVFIndexParams,
    native_state: std::sync::Arc<parking_lot::RwLock<Option<native::CachedState>>>,
}
