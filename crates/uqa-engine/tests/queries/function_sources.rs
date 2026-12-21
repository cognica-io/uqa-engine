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
fn function_sources_match_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/json_members.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonb_hashes.expected.json"),
        include_str!("../../../../tests/parity/pg18/json_record_selection.expected.json"),
        include_str!("../../../../tests/parity/pg18/json_record_arrays.expected.json"),
        include_str!("../../../../tests/parity/pg18/json_record_rows.expected.json"),
        include_str!("../../../../tests/parity/pg18/scalar_alias.expected.json"),
        include_str!("../../../../tests/parity/pg18/domain_source.expected.json"),
        include_str!("../../../../tests/parity/pg18/record_identity.expected.json"),
        include_str!("../../../../tests/parity/pg18/array_source.expected.json"),
        include_str!("../../../../tests/parity/pg18/scalar_source.expected.json"),
        include_str!("../../../../tests/parity/pg18/scalar_range_overloads.expected.json"),
        include_str!("../../../../tests/parity/pg18/calendar_and_numeric_bounds.expected.json"),
        include_str!("../../../../tests/parity/pg18/point_source.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonpath_sources.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonpath_predicates.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonpath_operators.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonpath_constraints.expected.json"),
        include_str!("../../../../tests/parity/pg18/range_endpoints.expected.json"),
        include_str!("../../../../tests/parity/pg18/range_families.expected.json"),
        include_str!("../../../../tests/parity/pg18/range_procedures.expected.json"),
        include_str!("../../../../tests/parity/pg18/range_polymorphism.expected.json"),
        include_str!("../../../../tests/parity/pg18/range_predicate_inputs.expected.json")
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
fn json_record_sources_match_postgresql_across_reopen(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/json_record_functions.expected.json"),
        include_str!("../../../../tests/parity/pg18/jsonb_producers.expected.json"),
        include_str!("../../../../tests/parity/pg18/json_record_targets.expected.json"),
    )]
    transcript: &str,
) {
    let mut reopen = false;
    crate::verify_with_reopen(provider, transcript, |case| {
        reopen |= case["id"] == "reopen";
        reopen
    });
}
