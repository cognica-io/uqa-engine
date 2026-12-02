//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use sha2::{Digest, Sha256};
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn wait_event_catalog_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/wait_event_catalog_oracle.expected.json"),
    );
    // PostgreSQL 18.4 SHA-256 of the UTF-8 fields separated by tabs and the rows separated by newlines.
    for (query, expected) in [
        ("SELECT type,name,description FROM pg_catalog.pg_wait_events ORDER BY type COLLATE \"C\",name COLLATE \"C\"",
         "11fb6516bd99a8310d7e712f99bc9445e393c1afb1bb0ff0146d1ab50d40b72a"),
        ("SELECT type,name,description FROM pg_catalog.pg_get_wait_events() WITH ORDINALITY ORDER BY ordinality",
         "bf7a6b271684fec851baa1048d26f329d6091ea75c046bd705df8913639100be"),
    ] {
        let result = engine.sql(query, &[]).unwrap();
        assert_eq!(result.rows.len(), 273);
        let mut digest = Sha256::new();
        for (index, row) in result.rows.iter().enumerate() {
            if index > 0 {
                digest.update(b"\n");
            }
            for (index, column) in ["type", "name", "description"].iter().enumerate() {
                if index > 0 {
                    digest.update(b"\t");
                }
                let Value::Str(field) = &row[*column] else { panic!("expected text in {column}") };
                digest.update(field.as_bytes());
            }
        }
        assert_eq!(format!("{:x}", digest.finalize()), expected, "{query}");
    }
}
