//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;
use uqa_sql::ColumnType;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn paths_retain_typed_selectors_and_result_rows(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
            "CREATE TABLE documents (id integer PRIMARY KEY, body jsonb, selector jsonpath,
                CHECK (body @? '$' AND NOT jsonb_path_exists(body, '$.banned')));
             INSERT INTO documents VALUES (1,'[1,2]','$[0]'),(2,'true','$'),(3,'{\"key\":3}','strict $.key');
             CREATE VIEW selected AS SELECT id,selector,v FROM documents CROSS JOIN LATERAL jsonb_path_query(body,selector) q(v);",
            &[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE documents SET selector = '$[last]' WHERE id=1;
             DELETE FROM documents WHERE id=2;
             INSERT INTO documents VALUES (4,'[3,4,5]','$[*] ? (@ > 3)');",
                &[],
            )
            .unwrap();
        },
        |db| {
            let error = db
                .sql(
                    r#"INSERT INTO documents VALUES (10,'{"banned":1}','$')"#,
                    &[],
                )
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("23514"), "{provider:?} {error}");
            let result = db
                .sql("SELECT id, selector, v FROM selected ORDER BY id, v", &[])
                .unwrap();
            assert_eq!(result.column_types[1], Some(ColumnType::JSONPath));
            assert_eq!(result.column_types[2], Some(ColumnType::JSONB));
            result.rows
        },
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 4);
    assert_eq!(before[0]["v"], Value::JsonB("1".into()));
    assert_eq!(before[1]["v"], Value::JsonB("true".into()));
    assert_eq!(after[0]["v"], Value::JsonB("2".into()));
    assert_eq!(before[2], after[1]);
    assert_eq!(after[1]["selector"], Value::Str("strict $.\"key\"".into()));
    assert_eq!(after[2]["id"], Value::Int(4));
    assert_eq!(after[2]["v"], Value::JsonB("4".into()));
    assert_eq!(after[3]["v"], Value::JsonB("5".into()));
}
