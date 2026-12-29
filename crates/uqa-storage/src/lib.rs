//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent and in-memory backing stores for UQA: documents, inverted
//! index, vector indexes (IVF), B-tree, in-memory spatial scan, block-max, and the
//! provider-neutral catalog and transaction contracts.

pub mod analyzer_binding;
pub mod analyzer_catalog;
pub mod analyzer_image;
pub use analyzer_binding::{AnalyzerBindingOwner, BoundAnalyzerRevision, FieldAnalyzerBinding};

pub mod backend;
pub mod backup;
pub mod block_max_index;
pub mod btree_index;
pub mod catalog_index_keys;
mod value_index_key;
pub use value_index_key::{ValueIndexEntry, ValueIndexKey};
pub mod catalog;
pub mod checkpoints;
pub mod clustered_postings;
pub mod diskann_index;
pub mod document_store;
pub mod encryption_key;
pub mod file_io;
pub use encryption_key::StorageEncryptionKey;
pub mod hnsw_index;
pub mod image_io;
pub mod index_abc;
pub mod index_manager;
pub mod index_types;
pub mod inverted_index;
pub mod ivf_index;
pub mod key_value;
pub mod large_object;
pub mod memory_capture;
pub mod model_records;
pub mod mvcc;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[allow(unsafe_code)]
// Narrow OS file calls; callers retain descriptor ownership and local arbitration.
pub mod native_file;
pub mod notifications;
pub mod numa;
pub mod read_control;
mod read_only_snapshot;
pub mod replication_log;
mod retained_memory;
pub mod two_phase;
pub use read_only_snapshot::ReadOnlySnapshot;
pub mod spatial_index;
mod spill_map;
pub mod statistics_maintenance;
pub mod temporary_file;
pub mod term_key;
pub mod transaction;
pub mod vector_index;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support;

pub use backend::{
    CommittedDataRevision, PersistentStorageBackend, PersistentStorageIdentity,
    PersistentStorageProvider, PersistentStorageSession, RelationVersionRange, StorageBackendError,
    StorageBackendResult, StorageHandle, StorageName, StorageReclamation, StorageSavepointId,
    StorageSessionAffinity, StorageSessionMismatch, StorageTransactionModel,
};
pub use block_max_index::{BlockMaxIndex, BlockMaxScorer, DEFAULT_BLOCK_SIZE};
pub use btree_index::BTreeIndex;
pub use catalog::{
    sequence_value_allocation, sequence_value_reservation, CatalogCacheRevisions, CatalogFacade,
    CatalogIndexRow, ColumnStatsInput, ColumnStatsRow, EdgeRow, ForeignServerRow, ForeignTableRow,
    GraphEntityFilter, GraphEntityKind, GraphSnapshot, GraphVertexRow, RelationIdentity,
    RelationKind, RelationSecurityRow, SchemaACLEntry, SchemaPrivileges, SchemaRow,
    SequenceACLEntry, SequenceLogResult, SequenceOptions, SequenceOwner, SequenceOwnerDependency,
    SequencePrivileges, SequenceReservationResult, SequenceRow, SequenceSecurityRow,
    SequenceSetValueResult, SequenceValueAllocation, SequenceValuePosition,
    SequenceValueReservation, TableACLEntry, TablePrivileges, TableSchema, VectorFieldSchema,
    ViewRow, MAX_GRAPH_ID_PAGE,
};
pub use clustered_postings::{
    MaterializedPostingCursor, PostingCursor, PostingScore, POSTING_CLUSTER_DOCS,
};
pub use document_store::{
    DocumentMetadata, DocumentStore, MemoryDocumentStore, MemoryDocumentStoreBuilder,
    RetainedDocumentFields, RetainedDocumentPage, RetainedDocumentStore,
    RetainedDocumentStoreBuilder, RetainedStoredDocument, SharedDocumentRow, StoredDocument,
    TupleLocation,
};
pub use hnsw_index::HNSWIndex;
pub use index_abc::Index;
pub use index_manager::{BTreeIndexHandle, IndexManager};
pub use index_types::{IndexDef, IndexType};
pub use inverted_index::{AnalyzerPhase, InvertedIndex, MemoryInvertedIndex};
pub use ivf_index::{IVFIndex, IVFState};
pub use key_value::{
    KeyValueBatch, KeyValueCatalog, KeyValueDocumentStore, KeyValueInvertedIndex,
    KeyValueStorageBackend, KeyValueStore, KeyValueVectorIndex, MemoryKeyValueStore,
};
pub use spatial_index::{haversine_distance, MemorySpatialIndex, SpatialIndex};
pub use term_key::TokenTermKey;
pub use transaction::{InMemoryTransaction, Snapshotable, TransactionError, TxResult};
pub use vector_index::{
    cosine_similarity, HNSWIndexParams, IVFIndexParams, MemoryVectorIndex, VectorBackgroundMoments,
    VectorIndex, VectorIndexOpenMode, VectorIndexSpec, VectorSecondMoment,
};

mod fts_index_stat;
pub use fts_index_stat::FtsIndexStat;
