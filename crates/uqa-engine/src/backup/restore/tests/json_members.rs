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
fn json_members_retain_source_and_binary_semantics(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(r#"CREATE TABLE documents(id int PRIMARY KEY, raw json, escaped json, payload jsonb, CHECK(jsonb_typeof(payload)='array'));
                CREATE VIEW expanded AS SELECT d.id, e.key, e.value::text AS original, e.ordinality AS pos
                  FROM documents d CROSS JOIN LATERAL json_each(d.raw) WITH ORDINALITY AS e;
                CREATE VIEW source_arrays AS SELECT d.id, e.value::text AS original
                  FROM documents d CROSS JOIN LATERAL json_array_elements(d.escaped) AS e;
                CREATE VIEW elements AS SELECT d.id, e AS member
                  FROM documents d CROSS JOIN LATERAL jsonb_array_elements(d.payload) AS e(item);
                CREATE INDEX by_size ON documents(jsonb_array_length(payload));
                INSERT INTO documents VALUES
                  (1,'{"k":1e2,"k":null}', '["\u0000"]', '[1,null]'),
                  (2,'{"b":"delete"}','["\udc00"]','[2]'),
                  (3,'{"k":"\u0061"}','[{"k":"\u0000"}]','[true]');"#,&[]).unwrap();
        },
        |db| {
            db.sql(
                r#"UPDATE documents SET raw='{"x":[1,  2]}',escaped='[["\ud800"]]',payload='["a",2,3]' WHERE id=1;
                DELETE FROM documents WHERE id=2;
                INSERT INTO documents VALUES (4,'{"z":false}','["\\u0000"]','[null]');"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql("SELECT * FROM expanded ORDER BY id,pos", &[])
                .unwrap()
                .rows;
            let binary = db
                .sql(
                    "SELECT id, member::text AS member FROM elements
                     WHERE member = 'null'::jsonb OR member = 'true'::jsonb ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            let ordered = db
                .sql(
                    "SELECT id, e.value::text AS member FROM documents d
                     CROSS JOIN LATERAL jsonb_array_elements(d.payload) WITH ORDINALITY AS e
                     WHERE jsonb_array_length(payload) > 1 ORDER BY id,e.ordinality",
                    &[],
                )
                .unwrap()
                .rows;
            let escaped = db
                .sql("SELECT id, original FROM source_arrays ORDER BY id", &[])
                .unwrap()
                .rows;
            (rows, binary, ordered, escaped)
        },
    );
    assert_eq!(before.0.len(), 4);
    assert_eq!(after.0.len(), 3);
    assert_eq!(before.0[0]["original"], Value::Str("1e2".into()));
    assert_eq!(before.0[1]["original"], Value::Str("null".into()));
    assert_eq!(before.0[3], after.0[1]);
    assert_eq!(after.0[0]["original"], Value::Str("[1,  2]".into()));
    assert_eq!(after.0[2]["id"], Value::Int(4));
    assert_eq!(before.1.len(), 2);
    assert_eq!(before.1[0]["id"], Value::Int(1));
    assert_eq!(before.1[0]["member"], Value::Str("null".into()));
    assert_eq!(after.1.len(), 2);
    assert_eq!(before.1[1], after.1[0]);
    assert_eq!(after.1[0]["member"], Value::Str("true".into()));
    assert_eq!(after.1[1]["id"], Value::Int(4));
    assert_eq!(after.1[1]["member"], Value::Str("null".into()));
    assert_eq!(before.3.len(), 3);
    assert_eq!(after.3.len(), 3);
    assert_eq!(before.3[0]["original"], Value::Str(r#""\u0000""#.into()));
    assert_eq!(before.3[1]["original"], Value::Str(r#""\udc00""#.into()));
    assert_eq!(before.3[2], after.3[1]);
    assert_eq!(after.3[0]["original"], Value::Str(r#"["\ud800"]"#.into()));
    assert_eq!(
        after.3[1]["original"],
        Value::Str(r#"{"k":"\u0000"}"#.into())
    );
    assert_eq!(after.3[2]["original"], Value::Str(r#""\\u0000""#.into()));
    assert_eq!(before.2.len(), 2);
    assert_eq!(before.2[1]["member"], Value::Str("null".into()));
    assert_eq!(after.2.len(), 3);
    assert_eq!(after.2[0]["member"], Value::Str(r#""a""#.into()));
}
