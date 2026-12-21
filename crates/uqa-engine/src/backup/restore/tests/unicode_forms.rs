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
fn unicode_forms_preserve_generated_values_and_stored_syntax(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE forms(
                    id integer PRIMARY KEY,
                    word text DEFAULT normalize('e\u{301}'),
                    folded text GENERATED ALWAYS AS (normalize(word,NFKC)) STORED,
                    CHECK (word IS NFC NORMALIZED)
                 );
                 INSERT INTO forms VALUES (1,'ﬁ'),(2,'ö'),(3,'각');
                 CREATE VIEW converted AS
                    SELECT id, folded, normalize(word,NFD) AS decomposed,
                           word IS NFD NORMALIZED AS ready
                    FROM forms;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE forms SET word='ℌ' WHERE id=1;
                 DELETE FROM forms WHERE id=2;
                 INSERT INTO forms(id) VALUES(4);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let data = db.sql("SELECT * FROM converted ORDER BY id", &[]).unwrap();
            let definition = db
                .sql("SELECT pg_get_viewdef('converted'::regclass) AS v", &[])
                .unwrap();
            (data.rows, definition.rows)
        },
    );
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(before.1, after.1);
    assert_eq!(before.0[2], after.0[1]);
    let text = |value: &Value| format_postgres_text(value, &ColumnType::Text, None).unwrap();
    assert_eq!(text(&before.0[0]["folded"]), "fi");
    assert_eq!(text(&after.0[0]["folded"]), "H");
    assert_eq!(text(&after.0[2]["folded"]), "é");
    assert_eq!(text(&after.0[2]["decomposed"]), "e\u{301}");
    assert_eq!(after.0[2]["ready"], Value::Bool(false));
}
