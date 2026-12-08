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
fn predefined_roles_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let engine = crate::open_test_provider(provider, &path);
    let transcript = include_str!("../../../../tests/parity/pg18/predefined_roles.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider != 0 {
        drop(engine);
        let mut reopened: serde_json::Value = serde_json::from_str(transcript).unwrap();
        reopened["cases"]
            .as_array_mut()
            .unwrap()
            .retain(|case| case["id"].as_str().unwrap().starts_with("reopen_"));
        crate::pg18_oracle::verify(
            &crate::open_test_provider(provider, &path),
            &reopened.to_string(),
        );
    }
}
