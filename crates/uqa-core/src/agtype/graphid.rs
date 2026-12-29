//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bit layout and numeric ranges shared by SQL and graph storage.

/// Number of bits reserved for the per-label sequence inside an AGE
/// `graphid`. The label id occupies the remaining high 16 bits.
pub const GRAPHID_LABEL_SHIFT: u32 = 48;

/// Reserved AGE label id for unlabeled vertices (`_ag_label_vertex`).
pub const VERTEX_DEFAULT_LABEL_ID: u32 = 1;

/// Reserved AGE label id for unlabeled edges (`_ag_label_edge`).
pub const EDGE_DEFAULT_LABEL_ID: u32 = 2;

/// First label id available to user labels.
pub const FIRST_USER_LABEL_ID: u32 = 3;

/// AGE uses all sixteen upper bits for the label identity.
pub const MAX_GRAPHID_LABEL_ID: u32 = u16::MAX as u32;

/// A zero prefix belongs to the raw entity namespace and does not identify
/// an AGE label. Raw vertices and edges can have multiple graph memberships.
pub const LABEL_IDS: std::ops::RangeInclusive<u32> = VERTEX_DEFAULT_LABEL_ID..=MAX_GRAPHID_LABEL_ID;

pub const MAX_GRAPHID_SEQUENCE: u64 = (1_u64 << GRAPHID_LABEL_SHIFT) - 1;

pub const fn graphid_bits(label: u32, entry: u64) -> u64 {
    ((label as u64) << GRAPHID_LABEL_SHIFT) | entry
}

/// Label id component of an AGE `graphid`.
#[must_use]
pub fn graphid_label_id(id: u64) -> u32 {
    let bytes = id.to_be_bytes();
    u32::from(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Sequence component of an AGE `graphid`.
#[must_use]
pub fn graphid_sequence(id: u64) -> u64 {
    id & MAX_GRAPHID_SEQUENCE
}
