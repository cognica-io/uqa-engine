//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{GraphLabelRegistry, GraphStoreError, LabelKind, MAX_GRAPHID_LABEL_ID};

#[test]
fn wraps_skips_live_labels_and_reuses_the_dropped_default_edge_slot() {
    let mut registry = GraphLabelRegistry {
        next_label_id: 32_767,
        ..Default::default()
    };
    for (name, id) in [("Before", 32_767), ("After", 32_768)] {
        assert_eq!(
            registry.register_label(name, LabelKind::Vertex).unwrap(),
            Some(id)
        );
    }
    registry.next_label_id = 65_535;
    assert_eq!(
        registry.register_label("Last", LabelKind::Edge).unwrap(),
        Some(65_535)
    );
    assert_eq!(
        registry
            .register_label("Wrapped", LabelKind::Vertex)
            .unwrap(),
        Some(3)
    );
    registry.remove_label(LabelKind::Edge.default_label_name());
    registry.next_label_id = 2 * 65_535 + 1;
    assert_eq!(
        registry
            .register_label("Reused", LabelKind::Vertex)
            .unwrap(),
        Some(2)
    );
    registry.observe(
        "Reused",
        crate::make_graphid(2, 1).unwrap(),
        LabelKind::Vertex,
    );
    assert_eq!(
        registry.label_identity("Reused"),
        Some((2, LabelKind::Vertex))
    );
    assert_eq!(
        registry.label_identity(LabelKind::Edge.default_label_name()),
        None
    );
    assert_eq!(
        registry.register_label("Next", LabelKind::Vertex).unwrap(),
        Some(4)
    );
}

#[test]
fn a_full_graph_consumes_one_cycle_and_an_available_slot_can_be_claimed() {
    let mut registry = GraphLabelRegistry {
        labels: (3..=MAX_GRAPHID_LABEL_ID)
            .map(|id| (id.to_string(), id))
            .collect(),
        next_label_id: 65_536,
        ..Default::default()
    };
    let mut reserved = Vec::new();
    let result = registry.register_label_with("extra", LabelKind::Vertex, |minimum| {
        reserved.push(minimum);
        Ok(minimum)
    });
    assert_eq!(result, Err(GraphStoreError::LabelLimit));
    assert_eq!(reserved, [65_536, 131_070]);
    assert_eq!(registry.next_label_id, 131_071);
    assert!(!registry.contains_label("extra"));
    assert_eq!(registry.remove_label("65534"), Some(65_534));
    assert_eq!(
        registry.register_label("extra", LabelKind::Edge).unwrap(),
        Some(65_534)
    );
}

#[test]
fn checks_the_position_the_durable_allocator_actually_reserved() {
    let mut registry = GraphLabelRegistry::default();
    assert_eq!(
        registry.register_label("live", LabelKind::Edge).unwrap(),
        Some(3)
    );
    let mut reserved = Vec::new();
    let assigned = registry
        .register_label_with("next", LabelKind::Vertex, |minimum| {
            reserved.push(minimum);
            Ok(minimum.max(65_536))
        })
        .unwrap();
    assert_eq!(assigned, Some(4));
    assert_eq!(reserved, [4, 65_539]);
    assert_eq!(registry.next_label_id, 65_540);
}
#[test]
fn free_slot_at_the_last_representable_reservation_can_be_allocated() {
    let mut registry = GraphLabelRegistry {
        next_label_id: u64::MAX - 1,
        ..Default::default()
    };
    assert_eq!(
        registry.register_label("High", LabelKind::Vertex).unwrap(),
        Some(65_534)
    );
    assert_eq!(registry.next_label_id, u64::MAX);
    assert!(matches!(
        registry.register_label("Overflow", LabelKind::Vertex),
        Err(GraphStoreError::IdExhausted(_))
    ));
}

#[test]
fn successive_relations_with_the_same_label_id_keep_separate_positions() {
    let mut registry = GraphLabelRegistry::default();
    let id = registry
        .register_label("entry", LabelKind::Vertex)
        .unwrap()
        .unwrap();
    assert!(registry.label_positions.is_empty());
    for cycle in [1, 2, u64::from(u32::MAX) + 1] {
        let position = cycle * u64::from(crate::MAX_GRAPHID_LABEL_ID) + u64::from(id);
        registry.next_label_id = position;
        assert_eq!(registry.remove_label("entry"), Some(id));
        assert!(!registry.label_positions.contains_key(&id));
        assert_eq!(
            registry.register_label("entry", LabelKind::Vertex).unwrap(),
            Some(id)
        );
        assert_eq!(registry.label_positions[&id], position);
        assert_eq!(registry.next_sequence(id).unwrap(), 1);
    }
}
