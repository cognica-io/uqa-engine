//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The first conflicting operands of an index build determine its detail.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn unique_build_order_matches_postgresql(#[case] provider: usize) {
    let transcript = include_str!("../../../../tests/parity/pg18/unique_build_order.expected.json");
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn unique_build_comparison_matches_postgresql(#[case] provider: usize) {
    let transcript =
        include_str!("../../../../tests/parity/pg18/unique_build_comparison.expected.json");
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}
