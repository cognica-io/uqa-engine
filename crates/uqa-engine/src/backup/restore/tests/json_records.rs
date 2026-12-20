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
fn json_records_keep_fields_defaults_and_indexes_after_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                r#"CREATE DOMAIN positive_record_id AS integer CHECK (VALUE > 0);
                CREATE TYPE event_row AS (n positive_record_id, v jsonb, tags text[]);
                CREATE TABLE event_inputs (id integer PRIMARY KEY, payload jsonb);
                INSERT INTO event_inputs VALUES
                    (1,'[{"n":1,"v":1,"tags":["old"]}]'),
                    (2,'[{"n":2,"v":false}]'),
                    (3,'[{"v":{"a":1},"tags":["kept"]}]');
                CREATE VIEW events AS SELECT id, e.n, e.v, e.tags
                    FROM event_inputs CROSS JOIN LATERAL jsonb_populate_recordset(
                        ROW(7,NULL,NULL)::event_row,payload) AS e;
                CREATE TABLE keys_from_json AS SELECT v FROM events;
                CREATE INDEX event_keys ON keys_from_json(v);"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                r#"UPDATE event_inputs SET payload='[{"n":4,"v":1.0,"tags":["new"]},{"n":5,"v":true}]' WHERE id=1;
                DELETE FROM event_inputs WHERE id=2;
                INSERT INTO event_inputs VALUES(4,'[{"n":6,"v":[1,2]}]');
                DELETE FROM keys_from_json WHERE v='false'::jsonb;
                INSERT INTO keys_from_json SELECT v FROM json_to_recordset('[{"v":1.00},{"v":true}]') AS f(v jsonb);"#,
                &[],
            ).unwrap();
        },
        |db| {
            let result = db
                .sql("SELECT id,n,v,tags FROM events ORDER BY id,n", &[])
                .unwrap();
            assert_eq!(result.column_types[2], Some(ColumnType::JSONB));
            let count = db
                .sql(
                    "SELECT count(*) AS n FROM keys_from_json WHERE v='1'::jsonb",
                    &[],
                )
                .unwrap();
            let valid = db
                .sql(
                    "SELECT jsonb_populate_record_valid(NULL::event_row,'{\"n\":0}') AS valid",
                    &[],
                )
                .unwrap();
            assert_eq!(valid.rows[0]["valid"], Value::Bool(false));
            (result.rows, count.rows[0]["n"].clone())
        },
    );
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 4);
    assert_eq!(before.0[2], after.0[2]);
    // A field inherited from the base can still reference its tuple bytes.
    let integer = |value: &Value| format_postgres_text(value, &ColumnType::Integer, None).unwrap();
    assert_eq!(integer(&after.0[2]["n"]), "7");
    assert_eq!(integer(&after.0[0]["n"]), "4");
    assert_eq!(after.0[3]["v"], Value::JsonB("[1, 2]".into()));
    assert_eq!(before.1, Value::Int(1));
    assert_eq!(after.1, Value::Int(2));
}
