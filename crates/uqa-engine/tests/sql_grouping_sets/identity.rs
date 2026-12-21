//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::open_test_provider as open;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn distinct_grouping_identity_matches_postgresql_before_folding_and_after_reopen(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("grouping.db");
    let engine = open(provider, &path);
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../uqa-sql/src/binding/preparation/tests/pg18_grouping_identity.json"
    )))
    .unwrap();
    crate::pg18_oracle::verify(&engine, &reference.to_string());
    if provider != 0 {
        drop(engine);
        let engine = open(provider, &path);
        let mut reference = reference;
        reference["cases"]
            .as_array_mut()
            .unwrap()
            .retain(|case| case["reopen"] == true);
        crate::pg18_oracle::verify(&engine, &reference.to_string());
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn grouped_predicates_and_case_expressions_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("conditions.db"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/grouped_predicates.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn aggregate_dependencies_keep_their_grouping_targets(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/grouping_dependencies.expected.json"),
        crate::reopen_at_marker(),
    );
}
