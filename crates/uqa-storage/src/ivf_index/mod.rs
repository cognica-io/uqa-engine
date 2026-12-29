//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! In-memory inverted-file vector index.
//!
//! The implementation is separated by responsibility: graph-independent
//! state, vector math, training, mutation, querying, and the public
//! [`crate::VectorIndex`] adapter. Below the training threshold queries scan
//! all vectors; trained indexes probe only the nearest centroid lists.

#![allow(clippy::cast_lossless, clippy::similar_names)]

mod background;
use background::Background;
pub use background::{IVFCellMoments, IVFDirectionalEstimate};
mod canonical;
pub(crate) mod image;
mod index;
mod math;
mod mutation;
mod owner;
mod prepare;
mod restore;
mod search;
mod snapshot;
mod spill;
mod state;
mod training;

pub use owner::IVFIndex;
pub use prepare::IVFMutation;
pub(crate) use spill::{IVFCanonicalBuilder, IVFReadIndex};
pub use spill::{IVFPreparedMetadata, IVFRestoreBuilder};
use state::IVFData;
pub use state::IVFMetadataSnapshot;
pub use state::IVFState;

#[cfg(test)]
mod capture_tests;
#[cfg(test)]
#[path = "tests/preparation.rs"]
mod preparation_tests;
#[cfg(test)]
mod tests;
