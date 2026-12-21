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
fn mutation_target_visibility_tracks_restored_columns(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE shipments (id int PRIMARY KEY, qty int, obsolete int);
                 INSERT INTO shipments VALUES (1,10,1),(2,20,2),(3,30,3);
                 CREATE FUNCTION ship(id int) RETURNS void LANGUAGE SQL BEGIN ATOMIC
                     INSERT INTO shipments(id) VALUES (id);
                 END;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE shipments DROP COLUMN obsolete;
                 ALTER TABLE shipments ADD COLUMN priority int;
                 UPDATE shipments SET qty=12 WHERE id=1;
                 DELETE FROM shipments WHERE id=2;
                 SELECT ship(4);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let errors = ["qty", "obsolete", "priority"].map(|name| {
                let sql = format!("INSERT INTO shipments AS dst (id) VALUES ({name})");
                let error = db.sql(&sql, &[]).unwrap_err();
                assert_eq!(error.sqlstate(), Some("42703"));
                error.detail().map(str::to_owned)
            });
            let rows = db
                .sql("SELECT id,qty FROM shipments ORDER BY id", &[])
                .unwrap()
                .rows;
            (errors, rows)
        },
    );
    let hidden = |name: &str| {
        Some(format!(
            r#"There is a column named "{name}" in table "dst", but it cannot be referenced from this part of the query."#
        ))
    };
    assert_eq!(before.0, [hidden("qty"), hidden("obsolete"), None]);
    assert_eq!(after.0, [hidden("qty"), None, hidden("priority")]);
    assert_eq!(before.1.len(), 3);
    assert_eq!(after.1.len(), 3);
    assert_eq!(before.1[2], after.1[1]);
    assert_ne!(before.1[0]["qty"], after.1[0]["qty"]);
    assert_eq!(after.1[2]["qty"], Value::Null);
}
