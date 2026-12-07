//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::expr::composites::TupleType;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_views_initialize_anonymous_record_types_in_the_reading_session(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE entries(id integer PRIMARY KEY, label text);
                    INSERT INTO entries VALUES (1,'original'), (2,'removed'), (3,'unchanged');
                    CREATE VIEW entry_rows AS SELECT id, ROW(id,label)::text AS contents FROM entries",
                &[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE entries SET label='changed' WHERE id=1;
                    DELETE FROM entries WHERE id=2;
                    INSERT INTO entries VALUES (4,'added');
                    CREATE OR REPLACE VIEW entry_rows AS
                        SELECT id, ROW(id,upper(label))::text AS contents FROM entries",
                &[],
            )
            .unwrap();
        },
        |db: &Engine| {
            let result = db
                .sql("SELECT contents FROM entry_rows ORDER BY id", &[])
                .unwrap();
            let marker = db.sql("SELECT ROW(true)", &[]).unwrap();
            let Some(Value::Row(row)) = marker.value_at(0, 0) else {
                panic!("missing record")
            };
            let identity =
                TupleType::from_row(row, Some(db), &ProductionControl::uncontrolled()).unwrap();
            assert_eq!(identity.modifier, 1);
            result
                .rows
                .into_iter()
                .map(|mut row| row.remove("contents").unwrap())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        ["(1,original)", "(2,removed)", "(3,unchanged)"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        changed,
        ["(1,CHANGED)", "(3,UNCHANGED)", "(4,ADDED)"].map(|s| Value::Str(s.into()))
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_views_read_fields_of_folded_rows(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE entries(id integer PRIMARY KEY, label text);
                 INSERT INTO entries VALUES (1,'first'), (2,'removed'), (3,'unchanged');
                 CREATE VIEW entry_fields AS SELECT s.id, s.label, (s.r).f1 AS tag, (s.r).f2 AS n
                     FROM (SELECT id, label, ROW('folded'::text, NULL::smallint) AS r FROM entries) AS s",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE entries SET label='updated' WHERE id=1;
                 DELETE FROM entries WHERE id=2;
                 INSERT INTO entries VALUES (4,'added')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT label FROM entry_fields
                 WHERE tag='folded' AND n IS NULL AND pg_typeof(n)::text='smallint' ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
            .into_iter()
            .map(|mut row| row.remove("label").unwrap())
            .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        ["first", "removed", "unchanged"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        changed,
        ["updated", "unchanged", "added"].map(|s| Value::Str(s.into()))
    );
}
