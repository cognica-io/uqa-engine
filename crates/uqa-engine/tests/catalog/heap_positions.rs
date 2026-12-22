//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The visible heap order survives updates, indexed key changes and reopen.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn heap_scans_and_mutations_follow_the_visible_version(#[case] provider: usize) {
    let transcript = include_str!("../../../../tests/parity/pg18/heap_positions.expected.json");
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn heap_queries_preserve_version_order_across_rollback(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/heap_ordered_queries.expected.json");
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}
