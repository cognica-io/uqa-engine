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
fn installed_text_search_catalog_rows_and_dictionary_chains_match_postgresql(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    super::verify_catalog_copy(
        &engine,
        include_str!("../../../../tests/parity/pg18/text_search_catalog_rows.json"),
    );
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/text_search_token_types_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn configuration_changes_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!(
            "../../../../tests/parity/pg18/text_search_configuration_oracle.expected.json"
        ),
    );
    super::verify_catalog_copy(
        &engine,
        include_str!("../../../../tests/parity/pg18/text_search_configured_mappings.json"),
    );
}
