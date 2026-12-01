//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn installed_icu_call_collations_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE TABLE source_text (id int, name text COLLATE "tr-x-icu"); CREATE VIEW lowered_text AS SELECT id, lower(name) AS folded FROM source_text; INSERT INTO source_text VALUES (1,'I')"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql("INSERT INTO source_text VALUES (2,'İstanbul')", &[])
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT folded, COLLATION FOR (folded) AS locale FROM lowered_text ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    assert_eq!(initial.len(), 1);
    assert_eq!(changed.len(), 2);
    assert_eq!(initial[0], changed[0]);
    assert_eq!(changed[0]["folded"], Value::Str("ı".into()));
    assert_eq!(changed[1]["folded"], Value::Str("istanbul".into()));
    for row in &changed {
        assert_eq!(row["locale"], Value::Str("\"tr-x-icu\"".into()));
    }
}
