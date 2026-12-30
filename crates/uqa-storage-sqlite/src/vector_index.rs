//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQLite-backed exact and IVF vector indexes.

use std::sync::Arc;

use rusqlite::params;
use uqa_core::{DocId, Payload, PostingEntry, PostingList};

use crate::connection::{ManagedConnection, Result as SQLiteResult, SQLiteError};
use uqa_storage::vector_index::{select_top_k_scored, validate_vector_values, VectorIndex};
use uqa_storage::StorageBackendResult;

mod brute_force;
mod codec;
mod diskann;
mod hnsw;
mod ivf;
mod native;

pub use brute_force::SQLiteVectorIndex;
pub use diskann::{RetainedSQLiteDiskANNCanonical, SQLiteDiskANNCanonical, SQLiteDiskANNHandle};
pub use hnsw::SQLiteHNSWIndex;
pub(crate) use hnsw::{HNSWGraphRegistry, NativeHNSWRecords};
pub(crate) use ivf::NativeIVFRecords;
pub use ivf::SQLiteIVFIndex;

use codec::{
    blob_to_vector, decode_doc_id, encode_doc_id, i64_to_usize, lookup_doc_id, usize_to_u64,
    validate_persisted_ordinal_sequence, validate_vector_ordinal_count, vector_to_blob,
};

type EncodedVector = (i64, Vec<u8>);
type EncodedDocVectors = (i64, Vec<EncodedVector>);

#[cfg(test)]
mod tests;
