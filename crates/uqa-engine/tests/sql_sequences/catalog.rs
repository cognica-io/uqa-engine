//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::postgresql(include_str!("../../../../tests/parity/pg18/sequence_catalog_oracle.expected.json"))]
#[case::apache_age(include_str!("../../../../tests/parity/pg18/age_sequence_catalog_oracle.expected.json"))]
fn sequence_catalog_matches_postgresql_18(
    #[case] transcript: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(&engine, transcript);
}
