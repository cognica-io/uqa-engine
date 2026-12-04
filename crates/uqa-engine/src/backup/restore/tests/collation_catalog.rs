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
            engine.sql(r#"CREATE TABLE source_text (id int, name text COLLATE "tr-x-icu");
                CREATE VIEW lowered_text AS SELECT id, lower(name) AS folded, name < 'Z' AS before_z FROM source_text;
                INSERT INTO source_text VALUES (1,'I'),(3,'Z'),(4,'Ö')"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql("UPDATE source_text SET name='A' WHERE id=3; DELETE FROM source_text WHERE id=4; INSERT INTO source_text VALUES (2,'İstanbul')", &[])
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT id, folded, before_z, COLLATION FOR (folded) AS locale FROM lowered_text ORDER BY folded",
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    for (rows, expected) in [
        (&initial, [(1, "ı", true), (4, "ö", true), (3, "z", false)]),
        (
            &changed,
            [(3, "a", true), (1, "ı", true), (2, "istanbul", true)],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, text, before_z)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["folded"], Value::Str(text.into()));
            assert_eq!(row["before_z"], Value::Bool(before_z));
            assert_eq!(row["locale"], Value::Str("\"tr-x-icu\"".into()));
        }
    }
}
