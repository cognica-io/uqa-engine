//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependent objects before and after a column type change.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_column_users_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_column_users.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("alter.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_column_identity_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_column_identity.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        matches!(
            case["id"].as_str(),
            Some("reopen" | "after" | "drop_trigger" | "permitted" | "changed")
        )
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_column_ownership_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_column_ownership.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        matches!(case["id"].as_str(), Some("reopen" | "ok"))
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_collation_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_collation.expected.json");
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("alter.db"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_index_rebuild_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_index_rebuild.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        matches!(
            case["id"].as_str(),
            Some("reopen" | "checkold" | "idx_after" | "partial_after" | "names_old" | "accept")
        )
    });
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn alter_type_explicit_collation_match_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/alter_type_explicit_collation.expected.json");
    crate::verify_with_reopen(provider, transcript, |case| {
        matches!(
            case["id"].as_str(),
            Some("reopen" | "change" | "del" | "valid")
        )
    });
}
