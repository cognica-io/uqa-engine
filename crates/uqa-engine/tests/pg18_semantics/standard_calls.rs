//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
fn standard_calls_match_postgresql_across_reopen(
    #[values(0, 1, 2, 3)] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/standard_calls.expected.json"),
        include_str!("../../../../tests/parity/pg18/view_grouping.expected.json"),
        include_str!("../../../../tests/parity/pg18/qualified_operator_grouping.expected.json"),
        include_str!("../../../../tests/parity/pg18/combined_sources.expected.json")
    )]
    transcript: &str,
) {
    let mut reopened = false;
    crate::verify_with_reopen(provider, transcript, |case| {
        reopened |= case["id"] == "reopen";
        reopened
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn standard_call_values_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/standard_call_values.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("functions"));
    crate::pg18_oracle::verify(&db, transcript);
}
