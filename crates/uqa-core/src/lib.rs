//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document supports, finite-support relations, posting storage, ranked views,
//! and shared value types for UQA.
//!
//! See `docs/plans/0001-uqa-engine-implementation-plan.md` Section 2.1 for the
//! algebraic invariants this crate must preserve.

pub mod agtype;
pub mod atomic;
pub mod cancel;
pub mod doc_set;
pub mod extensions;
mod float_text;
pub mod image_io;
pub mod io_usage;
pub mod json;
mod log_sequence_number;
pub mod memory;
pub mod notifications;
pub mod ordering;
pub mod posting_list;
pub mod predicate;
pub mod ranked_view;
pub mod relation;
mod relation_identity;
pub use log_sequence_number::LogSequenceNumber;
mod tuple_location;
pub use tuple_location::{TupleIdentifier, TupleIdentifierBytes, TupleLocation};
pub mod types;
pub mod vector_execution;

pub use cancel::{
    CancellationDeadline, CancellationReason, CancellationToken, QueryCancelled, ScheduledAction,
    SQLSTATE_QUERY_CANCELED,
};
pub use doc_set::DocSet;
pub use float_text::{format_float_pg, format_float_pg_with_control};
pub use posting_list::{GeneralizedPostingList, PostingList};
pub use predicate::{sql_null_test, Predicate, RangeEnd};
pub use ranked_view::RankedView;
pub use relation::{LogSemiring, Relation, RelationEntry, Semiring};
pub use relation_identity::{
    RelationIdentity, RelationName, RelationReference, RelationReferenceError,
    RelationReferenceInputError, RelationReferenceWork,
};
pub use types::value_image;
pub use types::work::Work as ValueInputWork;
pub use types::{
    clock_timestamp_micros, compare_bytes_with_control, fixed_char_comparison_text_with_control,
    jsonb_equality_key, jsonb_equality_key_with_control, write_jsonb_comparison_key,
    write_jsonb_equality_key, ArrayAssignmentError, ArrayTraversalError, ArrayValue,
    BitStringValue, BudgetedArrayElements, CivilTimeInput, ControlledArrayElements, DatumValue,
    DecimalValue, DiskANNIndexStats, DiskANNQueryStats, DocId, Edge, EdgeId, EnumLabelKey,
    EnumLabelKeyError, EnumLabelKeyParseError, EnumValue, ExpandedRecordBinding, FieldName,
    GeneralizedPayload, GeneralizedPostingEntry, IndexStats, IndexStatsBuilder, JSONValueDecoder,
    JsonbKeyError, LegacyVectorKind, LegacyVectorValue, OwnedIndexStats, OwnedValue, PathExpr,
    PathSegment, Payload, PostingEntry, RecordDatumField, RecordDescriptor, RecordFieldType,
    RecordIter, RecordIterMut, RecordValue, RowDescriptor, RowValue, TemporalDate,
    TemporalDateOrder, TemporalDateStyle, TemporalDateTime, TemporalInfinity, TemporalInputError,
    TemporalIntervalStyle, TemporalTimeZone, TemporalValue, TimeZoneAbbreviationSet,
    TimeZoneAbbreviations, TimeZoneInfo, TokenOccurrence, TokenOccurrenceError, TokenOffsets,
    Value, ValueCopyWork, ValueRetentionError, ValueRetirement, ValueSerialization,
    VectorGeneration, VectorPopulationStats, VectorQueryRoute, VectorReadStats, Vertex, VertexId,
    MAX_ENUM_LABEL_KEY_BYTES, POSTGRES_EPOCH_DAYS, POSTGRES_EPOCH_MICROS,
};

mod scored_entry;
pub use scored_entry::ScoredEntry;

pub mod catalog_acl;
pub mod catalog_identity;
pub mod catalog_index;
pub mod catalog_role;
pub mod catalog_schema;
pub mod catalog_sequence;
pub mod catalog_statistics;
pub mod replication_slot;

pub mod retrieval;
pub mod rpq;
