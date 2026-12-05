//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::reads(include_str!("../../../../tests/parity/pg18/row_security_oracle.expected.json"))]
#[case::writes(include_str!("../../../../tests/parity/pg18/row_security_writes_oracle.expected.json"))]
fn row_security_matches_postgresql(#[case] reference: &str, #[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(&engine, reference);
}
