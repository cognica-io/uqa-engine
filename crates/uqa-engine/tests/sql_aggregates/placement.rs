//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` aggregate levels, misplaced calls and hidden query targets.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn aggregate_placement_matches_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/aggregate_placement.expected.json"),
        include_str!("../../../../tests/parity/pg18/aggregate_contexts.expected.json"),
        include_str!("../../../../tests/parity/pg18/schema_reference_placement.expected.json"),
        include_str!("../../../../tests/parity/pg18/aggregate_call_identity.expected.json"),
        include_str!("../../../../tests/parity/pg18/grouped_windows.expected.json"),
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("placement.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}
