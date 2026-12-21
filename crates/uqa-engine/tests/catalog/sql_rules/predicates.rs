//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Analyze event predicates and replay them against persisted row images.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rule_predicate_diagnostics_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/rule_predicate_diagnostics.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("events.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rule_version_inputs_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/rule_version_inputs.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        case["id"] == "reopen" || case["id"] == "again"
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn transition_attributes_track_the_selected_row_and_catalog_address(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/event_attribute_addresses.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        case["id"] == "reopen" || case["id"] == "results"
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn rule_quoted_inputs_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/rule_quoted_inputs.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("events.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn event_alias_hints_follow_the_visible_relation_identity(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/event_relation_visibility.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("events.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}
