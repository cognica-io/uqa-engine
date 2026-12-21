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
fn unicode_forms_match_postgresql_after_reopen(#[case] provider: usize) {
    let mut reopened = false;
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/unicode_forms.expected.json"),
        |case| {
            reopened |= case["id"] == "reopen";
            reopened
        },
    );
}
