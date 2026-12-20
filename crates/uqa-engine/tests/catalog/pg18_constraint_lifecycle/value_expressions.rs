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
fn check_expression_identities_match_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../../tests/parity/pg18/sql_value_constraints.expected.json"),
        include_str!("../../../../../tests/parity/pg18/variadic_null_counts.expected.json"),
        include_str!("../../../../../tests/parity/pg18/builtin_call_metadata.expected.json")
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("functions"));
    crate::pg18_oracle::verify(&db, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn builtin_checks_resolve_after_reopen(#[case] provider: usize) {
    let mut reopen = false;
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../../tests/parity/pg18/builtin_check_calls.expected.json"),
        |case| {
            reopen |= case["id"] == "reopen";
            reopen
        },
    );
}
