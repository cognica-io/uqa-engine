//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE consumes sequence values until it finds a free label in the current graph.

use super::{
    GraphStoreError, GraphStoreResult, LabelKind, Registry, FIRST_USER_LABEL_ID,
    MAX_GRAPHID_LABEL_ID,
};
use crate::label_sequence_value;

#[cfg(test)]
mod tests;

pub(super) fn insert(
    registry: &mut impl Registry,
    label: &str,
    kind: LabelKind,
    mut reserve: impl FnMut(u64) -> GraphStoreResult<u64>,
) -> GraphStoreResult<u32> {
    let first = reserve(registry.next_label().max(1))?;
    let position =
        if (u64::from(FIRST_USER_LABEL_ID)..=u64::from(MAX_GRAPHID_LABEL_ID)).contains(&first) {
            // Imported entity IDs also advance the watermark, so this part of the first cycle is unused.
            first
        } else {
            available_position(registry, first, &mut reserve)?
        };
    let id = label_sequence_value(position);
    registry.set_next_label(position.checked_add(1).ok_or_else(overflow)?);
    if position != u64::from(id) {
        registry.put_position(id, position).map_err(Into::into)?;
    }
    registry.put_label(label, id).map_err(Into::into)?;
    registry.put_kind(label, kind).map_err(Into::into)?;
    Ok(id)
}

fn overflow() -> GraphStoreError {
    GraphStoreError::IdExhausted("graph label reservation overflow".into())
}

fn available_position(
    registry: &mut impl Registry,
    first: u64,
    reserve: &mut impl FnMut(u64) -> GraphStoreResult<u64>,
) -> GraphStoreResult<u64> {
    // The sixteen-bit domain bounds this temporary index at 8 KiB regardless of graph size.
    let mut occupied = [0u64; 1024];
    let mut mark = |id: u32| {
        if id <= MAX_GRAPHID_LABEL_ID {
            occupied[(id / 64) as usize] |= 1 << (id % 64);
        }
    };
    for kind in [LabelKind::Vertex, LabelKind::Edge] {
        if !registry.dropped(kind.default_label_id()) {
            mark(kind.default_label_id());
        }
    }
    for (_, id) in registry.user_labels() {
        mark(id);
    }
    let mut position = first;
    let mut remaining = MAX_GRAPHID_LABEL_ID;
    loop {
        let mut candidate = position;
        loop {
            let id = label_sequence_value(candidate);
            if occupied[(id / 64) as usize] & (1 << (id % 64)) == 0 {
                break;
            }
            remaining -= 1;
            if remaining == 0 {
                // Account for the occupied suffix through the same sequence that owns successful reservations.
                let consumed = if position == candidate {
                    position
                } else {
                    reserve(candidate)?
                };
                registry.set_next_label(consumed.checked_add(1).ok_or_else(overflow)?);
                return Err(GraphStoreError::LabelLimit);
            }
            candidate = candidate.checked_add(1).ok_or_else(overflow)?;
        }
        if candidate == position {
            return Ok(position);
        }
        position = reserve(candidate)?;
    }
}
