//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check direct parentage, retained constraint kinds and partition dependencies against `PostgreSQL` 18.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_index_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/partition_constraint_index.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_copies_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/partition_constraint_copies.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_reuse_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/partition_constraint_reuse.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_family_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/partition_constraint_family.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_tree_matches_postgresql(
    #[case] provider: usize,
    #[values(
    include_str!("../../../../tests/parity/pg18/partition_constraint_tree.expected.json"),
    include_str!("../../../../tests/parity/pg18/partition_foreign_key_parent.expected.json")
    )]
    transcript: &str,
) {
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_constraint_shape_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/partition_constraint_shape.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_key_collations_match_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/partition_collation_declarations.expected.json"),
        include_str!("../../../../tests/parity/pg18/partition_collation_providers.expected.json"),
        include_str!("../../../../tests/parity/pg18/partition_collation_constraints.expected.json"),
        include_str!("../../../../tests/parity/pg18/partition_collation_clauses.expected.json")
    )]
    transcript: &str,
) {
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}
