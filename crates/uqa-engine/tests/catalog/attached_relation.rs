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
fn attached_relation_diagnostics_match_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/attached_relation_names.expected.json"),
        include_str!("../../../../tests/parity/pg18/attached_relation_search_path.expected.json"),
        include_str!("../../../../tests/parity/pg18/attached_relation_policies.expected.json")
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("attachments"));
    crate::pg18_oracle::verify(&db, transcript);
}
