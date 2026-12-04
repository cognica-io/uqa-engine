//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
fn table_placement_matches_postgresql(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/table_placement_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn reopened_partitioned_tables_pass_their_method_to_new_partitions(
    #[values(1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("database");
    {
        let engine = crate::open_test_provider(provider, &path);
        engine
            .sql(
                "CREATE TABLE parent(i integer) PARTITION BY RANGE(i) USING heap",
                &[],
            )
            .unwrap();
    }
    let engine = crate::open_test_provider(provider, &path);
    engine.sql("CREATE TABLE child PARTITION OF parent FOR VALUES FROM (0) TO (10) PARTITION BY RANGE(i)", &[]).unwrap();
    let rows = engine.sql("SELECT relname, relam::bigint AS method FROM pg_catalog.pg_class WHERE relname IN ('parent', 'child') ORDER BY relname", &[]).unwrap().rows;
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(
            row["method"],
            uqa_core::Value::Int(i64::from(uqa_sql::catalog::access_methods::HEAP.oid.0))
        );
    }
}
