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
fn composite_stars_match_postgresql_across_reopen(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/composite_stars.expected.json"),
        include_str!("../../../../tests/parity/pg18/stored_composite_stars.expected.json"),
        include_str!("../../../../tests/parity/pg18/stored_row_fields.expected.json"),
        include_str!("../../../../tests/parity/pg18/row_source_names.expected.json"),
        include_str!("../../../../tests/parity/pg18/stored_range_names.expected.json"),
        include_str!("../../../../tests/parity/pg18/stored_join_names.expected.json"),
        include_str!("../../../../tests/parity/pg18/stored_join_inputs.expected.json"),
        include_str!("../../../../tests/parity/pg18/row_constructor_casts.expected.json"),
        include_str!("../../../../tests/parity/pg18/grouped_composite_fields.expected.json"),
        include_str!("../../../../tests/parity/pg18/grouping_target_positions.expected.json")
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
fn volatile_composite_stars_match_postgresql_per_field(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("fields"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../tests/parity/pg18/volatile_composite_stars.expected.json"),
    );
}
