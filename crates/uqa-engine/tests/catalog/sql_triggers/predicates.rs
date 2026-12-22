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
fn trigger_predicate_diagnostics_match_postgresql(#[case] provider: usize) {
    let transcript = include_str!(
        "../../../../../tests/parity/pg18/trigger_predicate_diagnostics.expected.json"
    );
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("events.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn trigger_version_inputs_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/trigger_version_inputs.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        case["id"] == "reopen" || case["id"] == "again"
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn trigger_statement_predicates_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/trigger_statement_predicates.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        case["id"] == "reopen" || case["id"] == "after"
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn trigger_statement_selection_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/trigger_statement_selection.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        case["id"] == "reopen" || case["id"] == "after"
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn trigger_statement_order_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../../tests/parity/pg18/trigger_statement_order.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        matches!(
            case["id"].as_str(),
            Some(
                "reopen"
                    | "after"
                    | "clear"
                    | "disable"
                    | "early_role"
                    | "replica"
                    | "enable"
                    | "change"
                    | "role"
            )
        )
    });
}
