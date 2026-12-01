//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::cypher::{executor::PatternCache, parse_cypher, CypherClause};
use crate::MemoryGraphStore;
use std::collections::BTreeMap;

#[test]
fn bound_start_vertex_does_not_enumerate_unrelated_vertices() {
    let query = parse_cypher("MATCH (a) RETURN a").unwrap();
    let CypherClause::Match(clause) = &query.clauses[0] else {
        panic!("expected MATCH");
    };
    let vertex = Vertex::new(1, "item");
    let seed = BindingRow::from([("a".into(), Binding::Vertex(vertex.clone()))]);
    let mut store = MemoryGraphStore::new();
    store.create_graph("g").unwrap();
    store.add_vertex(vertex, "g").unwrap();
    let params = BTreeMap::new();
    let patterns = PatternCache::new(&uqa_core::memory::ProductionControl::uncontrolled());
    let measure = |store: &MemoryGraphStore| {
        let reader = StatementReader::new(store, "g", &params, &patterns);
        allocation_counter::measure(|| {
            let rows = reader
                .match_path_pattern(&clause.patterns[0], &seed)
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert!(matches!(&rows[0]["a"], Binding::Vertex(v) if v.vertex_id == 1));
        })
    };
    let small = measure(&store);
    for id in 2..=4096 {
        store.add_vertex(Vertex::new(id, "item"), "g").unwrap();
    }
    let large = measure(&store);
    assert_eq!(small.count_total, large.count_total);
    assert_eq!(small.bytes_total, large.bytes_total);
}

#[test]
fn unnamed_trails_skip_properties_and_named_trails_preserve_all_graphid_bits() {
    let high = crate::make_graphid(32_768, 1).unwrap();
    let last = crate::make_graphid(65_535, 1).unwrap();
    let mut vertex = Vertex::new(last, "item");
    vertex
        .properties
        .insert("payload".into(), Value::Str("x".repeat(64 * 1024)));
    let mut edge = Edge::new(high + 1, high, last, "link");
    edge.properties.clone_from(&vertex.properties);
    let mut trail = Vec::new();
    let allocated = allocation_counter::measure(|| {
        push_trail_vertex(&mut trail, &vertex, false).unwrap();
        push_trail_edge(&mut trail, &edge, &vertex, false).unwrap();
    });
    assert!(trail.is_empty());
    assert_eq!(allocated.count_total, 0);
    push_trail_edge(&mut trail, &edge, &vertex, true).unwrap();
    assert_eq!(
        trail,
        [
            agtype::edge_to_value(&edge).unwrap(),
            agtype::vertex_to_value(&vertex).unwrap()
        ]
    );

    assert_eq!(
        agtype::edge_start_id(&trail[0]),
        Some(-9_223_372_036_854_775_807)
    );
    assert_eq!(agtype::edge_end_id(&trail[0]), Some(-281_474_976_710_655));
    assert_eq!(agtype::entity_id(&trail[1]), Some(-281_474_976_710_655));
}
