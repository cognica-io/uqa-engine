//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog signatures, qualification and exact overload lookup before and after reopening.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn object_addresses_match_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/object_addresses.expected.json"),
        crate::reopen_at_marker(),
    );
}
