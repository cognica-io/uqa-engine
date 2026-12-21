//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;
use uqa_sql::{result::format_postgres_text, ColumnType};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn standard_calls_preserve_spelling_and_typed_results(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE tokens(id integer PRIMARY KEY, word text DEFAULT trim('x' FROM 'xfourx'), stem text GENERATED ALWAYS AS (substring(word FROM 2)) STORED, payload bytea, bits bit(4), CHECK (position('!' IN word) = 0));
                 INSERT INTO tokens VALUES (1,'one',DEFAULT,'\\x00ff00',B'1100'),(2,'two',DEFAULT,'\\x00',B'0101'),(3,'three',DEFAULT,'\\x00aa',B'0001');
                 CREATE VIEW word_view AS SELECT id,stem,overlay(word PLACING 'Z' FROM 2 FOR 1) AS changed,trim(leading '\\x00'::bytea FROM payload) AS remaining,overlay(bits PLACING B'10' FROM 2 FOR 2) AS packed,btrim(word) AS ordinary FROM tokens;
                 CREATE FUNCTION plain_word(x text) RETURNS text LANGUAGE SQL IMMUTABLE RETURN substring(trim(trailing FROM x) FROM 1);",&[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE tokens SET word='one!',payload='\\x1111' WHERE id=1",
                &[],
            )
            .unwrap_err();
            db.sql(
                "UPDATE tokens SET word='first',payload='\\x00fe',bits=B'1110' WHERE id=1;
                 DELETE FROM tokens WHERE id=2;
                 INSERT INTO tokens(id,payload,bits) VALUES(4,'\\x000044',B'0011');
                 ALTER TABLE tokens RENAME COLUMN word TO label;",
                &[],
            )
            .unwrap();
        },
        |db| {
            let data = db
                .sql(
                    "SELECT id,stem,changed,remaining,packed,ordinary FROM word_view ORDER BY id",
                    &[],
                )
                .unwrap();
            let defs=db.sql("SELECT pg_get_viewdef('word_view'::regclass) AS v,pg_get_functiondef('plain_word(text)'::regprocedure) AS f",&[]).unwrap();
            (data.rows, defs.rows)
        },
    );
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(before.0[2], after.0[1]);
    let text = |v: &Value| format_postgres_text(v, &ColumnType::Text, None).unwrap();
    assert_eq!(text(&before.0[0]["changed"]), "oZe");
    assert_eq!(text(&after.0[0]["stem"]), "irst");
    assert_eq!(text(&after.0[2]["ordinary"]), "four");
    assert_eq!(
        format_postgres_text(&after.0[2]["remaining"], &ColumnType::Bytea, None).unwrap(),
        r"\x44"
    );
    assert_eq!(
        format_postgres_text(&after.0[0]["packed"], &ColumnType::Bit(None), None).unwrap(),
        "1100"
    );
    assert!(text(&before.1[0]["v"]).contains("OVERLAY(word PLACING"));
    let view = text(&after.1[0]["v"]);
    assert!(view.contains("OVERLAY(label PLACING"));
    assert!(view.contains("btrim(label)"));
    assert!(view.contains("TRIM(LEADING"));
    assert_eq!(before.1[0]["f"], after.1[0]["f"]);
    assert!(text(&after.1[0]["f"]).contains("SUBSTRING(TRIM(TRAILING FROM x) FROM 1)"));
}
