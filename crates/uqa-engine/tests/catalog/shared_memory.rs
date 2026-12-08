//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::Engine;
use uqa_storage::numa::NUMATopology;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn shared_memory_views_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("shmem"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/shared_memory_allocations.expected.json"),
    );
    verify_numa(&engine);
}

fn verify_numa(engine: &Engine) {
    let result = engine
        .sql("SELECT pg_catalog.pg_numa_available() AS available", &[])
        .unwrap();
    let available = result.rows[0]["available"] == Value::Bool(true);
    assert_eq!(available, uqa_storage::numa::available());
    let result = engine.sql(
        "SELECT name, numa_node, size FROM pg_catalog.pg_shmem_allocations_numa",
        &[],
    );
    if !available {
        let error = result.unwrap_err();
        assert_eq!(error.sqlstate(), Some("XX000"));
        assert_eq!(
            error.to_string(),
            uqa_storage::numa::NUMAError::Unavailable.to_string()
        );
        return;
    }
    let topology = NUMATopology::detect().unwrap();
    let allocations = engine.sql(
        "SELECT name,off,allocated_size FROM pg_catalog.pg_shmem_allocations WHERE off IS NOT NULL AND name IS NOT NULL", &[],
    ).unwrap();
    let rows = result.unwrap().rows;
    assert_eq!(
        rows.len(),
        allocations.rows.len() * (topology.node_count() + 1)
    );
    for region in allocations.rows {
        let nodes: Vec<_> = rows
            .iter()
            .filter(|row| row["name"] == region["name"])
            .collect();
        assert_eq!(nodes.len(), topology.node_count() + 1);
        for node in 0..topology.node_count() {
            assert!(nodes
                .iter()
                .any(|row| row["numa_node"] == Value::Int(node as i64)));
        }
        assert!(nodes.iter().any(|row| row["numa_node"] == Value::Null));
        let page = topology.page_size() as u64;
        let offset = bytes(&region["off"]);
        let end = offset + bytes(&region["allocated_size"]);
        let expected = (end.div_ceil(page) - offset / page) * page;
        let total: u64 = nodes
            .iter()
            .map(|row| {
                let size = bytes(&row["size"]);
                assert_eq!(size % page, 0);
                size
            })
            .sum();
        assert_eq!(total, expected);
    }
}

fn bytes(value: &Value) -> u64 {
    let Value::Int(count) = value else {
        panic!("expected a byte count, got {value:?}");
    };
    u64::try_from(*count).unwrap()
}
