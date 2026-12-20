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
fn scalar_sources_keep_their_stored_calls_and_null_rows(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE names(id int PRIMARY KEY, label text);
                 INSERT INTO names VALUES (1,'OLD'), (2,'REMOVED'), (3,'FIXED');
                 CREATE VIEW folded AS SELECT id, t AS folded_text FROM names
                      CROSS JOIN LATERAL pg_catalog.lower(label) AS t(value);",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE names SET label='NEW' WHERE id=1;
                 DELETE FROM names WHERE id=2;
                 INSERT INTO names VALUES (4,NULL);
                 CREATE VIEW expanded AS
                 SELECT * FROM ROWS FROM (upper('a'), generate_series(1,2))
                      WITH ORDINALITY AS t(label, n, ord);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT id,folded_text, pg_typeof(folded_text)::text AS result_type
                   FROM folded ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            let present = db
                .sql("SELECT to_regclass('expanded') IS NOT NULL AS present", &[])
                .unwrap()
                .rows;
            let expanded = (present[0]["present"] == Value::Bool(true)).then(|| {
                db.sql("SELECT * FROM expanded ORDER BY ord", &[])
                    .unwrap()
                    .rows
            });
            (rows, expanded)
        },
    );
    let text = |value: &Value| format_postgres_text(value, &ColumnType::Text, None).unwrap();
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(text(&before.0[0]["folded_text"]), "old");
    assert_eq!(text(&before.0[1]["folded_text"]), "removed");
    assert_eq!(text(&after.0[0]["folded_text"]), "new");
    assert_eq!(before.0[2], after.0[1]);
    assert_eq!(after.0[2]["folded_text"], Value::Null);
    assert_eq!(text(&after.0[2]["result_type"]), "text");
    assert!(before.1.is_none());
    let expanded = after.1.unwrap();
    assert_eq!(expanded.len(), 2);
    assert_eq!(text(&expanded[0]["label"]), "A");
    assert_eq!(expanded[1]["label"], Value::Null);
    assert_eq!(expanded[1]["ord"], Value::Int(2));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn range_sources_restore_the_selected_family_and_nullable_endpoints(#[case] provider: Provider) {
    use Value::{Bool, Int, Null};

    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE periods(id int PRIMARY KEY, r int4range, m int8multirange);
                 INSERT INTO periods VALUES (1,'[1,8)','{[1,3),[5,7)}'),(2,'[3,4)','{}'),(3,'empty',NULL);
                 CREATE VIEW ends AS SELECT id, lo, hi, included
                    FROM periods CROSS JOIN LATERAL pg_catalog.lower(r) l(lo)
                                 CROSS JOIN LATERAL upper(m) h(hi)
                                 CROSS JOIN LATERAL multirange_contains_range(m, '[5,6)') c(included);",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE periods SET r='[4,7)',m='{[8,11)}' WHERE id=1;
                 DELETE FROM periods WHERE id=2;
                 INSERT INTO periods VALUES (4,NULL,'{[5,6)}');",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db.sql("SELECT * FROM ends ORDER BY id", &[]).unwrap();
            assert_eq!(
                result.column_types.as_slice(),
                &[
                    Some(ColumnType::Integer),
                    Some(ColumnType::Integer),
                    Some(ColumnType::BigInteger),
                    Some(ColumnType::Boolean)
                ]
            );
            result
                .rows
                .into_iter()
                .map(|row| {
                    (
                        row["id"].clone(),
                        row["lo"].clone(),
                        row["hi"].clone(),
                        row["included"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        before,
        [
            (Int(1), Int(1), Int(7), Bool(true)),
            (Int(2), Int(3), Null, Bool(false)),
            (Int(3), Null, Null, Null)
        ]
    );
    assert_eq!(
        after,
        [
            (Int(1), Int(4), Int(11), Bool(false)),
            (Int(3), Null, Null, Null),
            (Int(4), Null, Int(6), Bool(true))
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn check_expression_identities_survive_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE DOMAIN past_day AS date CHECK (VALUE <= CURRENT_DATE);
                CREATE TABLE history (id integer PRIMARY KEY, d past_day, description text,
                    CONSTRAINT supplied CHECK(num_nonnulls(d,description)=1),
                    CONSTRAINT current_clock CHECK(CURRENT_TIMESTAMP(2) IS NOT NULL));
                INSERT INTO history VALUES (1, DATE '2001-01-01', NULL), (2, NULL, 'removed'), (3, NULL, 'kept');", &[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE history SET d=NULL,description='changed' WHERE id=1;
                DELETE FROM history WHERE id=2;
                INSERT INTO history VALUES (4, DATE '2002-01-01', NULL);
                ALTER TABLE history DROP CONSTRAINT current_clock;
                ALTER TABLE history ADD CONSTRAINT local_clock CHECK(LOCALTIME(3) IS NOT NULL);",
                &[],
            )
            .unwrap();
        },
        |db| {
            for sql in [
                "INSERT INTO history VALUES(9,NULL,NULL)",
                "INSERT INTO history VALUES(9,CURRENT_DATE+1,NULL)",
            ] {
                let error = db.sql(sql, &[]).unwrap_err();
                assert_eq!(error.sqlstate(), Some("23514"), "{provider:?} {error}");
            }
            let checks = db.sql("SELECT conname, pg_get_expr(conbin,conrelid) AS expression FROM pg_constraint WHERE conrelid='history'::regclass AND contype='c' ORDER BY conname", &[]).unwrap();
            let rows = db.sql("SELECT * FROM history ORDER BY id", &[]).unwrap();
            (checks.rows, rows.rows)
        },
    );
    assert_eq!(before.0[0]["conname"], Value::Str("current_clock".into()));
    assert_eq!(after.0[0]["conname"], Value::Str("local_clock".into()));
    assert_eq!(before.0[1], after.0[1]);
    assert_eq!(before.1[2], after.1[1]);
    assert_eq!(after.1[0]["description"], Value::Str("changed".into()));
    assert_eq!(after.1[2]["id"], Value::Int(4));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn generate_series_preserves_scales_and_zones_across_restores(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE bounds(id integer PRIMARY KEY, last_value numeric);
                INSERT INTO bounds VALUES(1,1),(2,1.5),(3,0);
                CREATE VIEW steps AS SELECT id,n FROM bounds
                    CROSS JOIN LATERAL pg_catalog.generate_series(0,last_value,0.50) AS s(n);
                CREATE VIEW instants AS SELECT * FROM generate_series(
                    timestamptz '2024-03-09 12:00+00', timestamptz '2024-03-11 12:00+00',
                    interval '1 day','America/New_York') AS t(instant);",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE bounds SET last_value=0.5 WHERE id=1;
                DELETE FROM bounds WHERE id=2;
                INSERT INTO bounds VALUES(4,1.0);
                CREATE VIEW month_ends AS SELECT generate_series(
                    timestamp '2024-01-31', timestamp '2024-03-31',interval '1 month') AS day;",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql("SELECT id,n::text AS term FROM steps ORDER BY id,n", &[])
                .unwrap()
                .rows;
            let instants = db
                .sql("SELECT instant FROM instants ORDER BY instant", &[])
                .unwrap()
                .rows;
            let added = db
                .sql(
                    "SELECT to_regclass('month_ends') IS NOT NULL AS present",
                    &[],
                )
                .unwrap();
            let months = (added.rows[0]["present"] == Value::Bool(true)).then(|| {
                db.sql("SELECT day FROM month_ends ORDER BY day", &[])
                    .unwrap()
                    .rows
            });
            (rows, instants, months)
        },
    );
    assert_eq!(before.0.len(), 8);
    assert_eq!(after.0.len(), 6);
    assert_eq!(after.0[1]["term"], Value::Str("0.50".into()));
    assert_eq!(after.0[5]["term"], Value::Str("1.00".into()));
    assert_eq!(before.1, after.1);
    assert_eq!(after.1.len(), 3);
    assert!(before.2.is_none());
    assert_eq!(after.2.unwrap().len(), 3);
}
