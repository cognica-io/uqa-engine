//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn scalar_overloads_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("scalars"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../tests/parity/pg18/scalar_overloads.expected.json"),
    );
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../tests/parity/pg18/binary_overloads.expected.json"),
    );
}
