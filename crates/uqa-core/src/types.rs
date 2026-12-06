//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Core value types for UQA: doc ids, payloads, posting entries, and the
//! dynamic [`Value`] used inside payload fields.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Document identifier.
///
/// `u64` addresses up to ~1.8e19 documents while keeping the on-disk
/// representation compact at 8 bytes per posting entry head.
pub type DocId = u64;

/// Field name within a document.
pub type FieldName = String;

/// One string-key or integer-index step in a hierarchical-document path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

/// A path expression - a sequence of [`PathSegment`]s navigating a
/// hierarchical document.
pub type PathExpr = Vec<PathSegment>;

mod array;
mod bit_string;
mod datum;
mod decimal;
mod enum_value;
mod graph;
mod graph_phi;
mod index_stats;
mod jsonb;
mod legacy_vector;
mod occurrence;
mod posting;
mod record;
mod row;
mod temporal;
mod value;
pub(crate) mod work;
pub use value::image as value_image;

pub use array::{
    ArrayAssignmentError, ArrayTraversalError, ArrayValue, BudgetedArrayElements,
    ControlledArrayElements,
};
pub use bit_string::BitStringValue;
pub use datum::{DatumValue, RecordDatumField};
pub use decimal::DecimalValue;
pub use enum_value::{
    EnumLabelKey, EnumLabelKeyError, EnumLabelKeyParseError, EnumValue, MAX_ENUM_LABEL_KEY_BYTES,
};
pub use graph::{Edge, EdgeId, Vertex, VertexId};
pub use graph_phi::{
    GraphPhiEnvelope, GraphPhiPayload, GRAPH_PHI_EDGES_FIELD, GRAPH_PHI_FIELD,
    GRAPH_PHI_VERTICES_FIELD,
};
pub use index_stats::{
    DiskANNIndexStats, DiskANNQueryStats, IndexStats, IndexStatsBuilder, OwnedIndexStats,
    VectorGeneration, VectorPopulationStats, VectorQueryRoute, VectorReadStats,
};
pub use jsonb::{
    jsonb_equality_key, jsonb_equality_key_with_control, write_jsonb_comparison_key,
    write_jsonb_equality_key, JsonbKeyError,
};
pub use legacy_vector::{LegacyVectorKind, LegacyVectorValue};
pub use occurrence::{TokenOccurrence, TokenOccurrenceError, TokenOffsets};
pub use posting::{GeneralizedPayload, GeneralizedPostingEntry, Payload, PostingEntry};
pub use record::{ExpandedRecordBinding, RecordDescriptor, RecordIter, RecordIterMut, RecordValue};
pub use row::{RecordFieldType, RowDescriptor, RowValue};
pub use temporal::{
    clock_timestamp_micros, CivilTimeInput, TemporalDate, TemporalDateOrder, TemporalDateStyle,
    TemporalDateTime, TemporalInfinity, TemporalInputError, TemporalIntervalStyle,
    TemporalTimeZone, TemporalValue, TimeZoneAbbreviationSet, TimeZoneAbbreviations, TimeZoneInfo,
    POSTGRES_EPOCH_DAYS, POSTGRES_EPOCH_MICROS,
};
pub use value::OwnedValue;
pub use value::{
    compare_bytes_with_control, fixed_char_comparison_text_with_control, JsonValueDecoder, Value,
    ValueCopyWork, ValueRetentionError, ValueRetirement, ValueSerialization,
};

#[cfg(test)]
mod tests;
