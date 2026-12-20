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
fn temporal_routines_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("clock"));
    for transcript in [
        include_str!("../../../../tests/parity/pg18/temporal_bin.expected.json"),
        include_str!("../../../../tests/parity/pg18/temporal_picture.expected.json"),
        include_str!("../../../../tests/parity/pg18/temporal_extra.expected.json"),
        include_str!("../../../../tests/parity/pg18/temporal_stored.expected.json"),
        include_str!("../../../../tests/parity/pg18/temporal_zones.expected.json"),
        include_str!("../../../../tests/parity/pg18/temporal_review.expected.json"),
    ] {
        crate::pg18_oracle::verify(&db, transcript);
    }
}
