//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Statement and transaction rechecks for primary keys and unique constraints.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn deferrable_keys_match_postgresql_through_reopen(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/deferrable_key_modes.expected.json"),
        include_str!("../../../../tests/parity/pg18/deferrable_key_ddl.expected.json"),
        include_str!("../../../../tests/parity/pg18/deferrable_key_conflicts.expected.json"),
        include_str!("../../../../tests/parity/pg18/deferrable_key_recovery.expected.json"),
        include_str!("../../../../tests/parity/pg18/deferrable_key_partitions.expected.json"),
        include_str!("../../../../tests/parity/pg18/foreign_key_index_columns.expected.json")
    )]
    transcript: &str,
) {
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}
