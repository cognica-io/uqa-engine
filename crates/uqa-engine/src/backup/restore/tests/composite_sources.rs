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
fn composite_sources_preserve_domains_fields_and_stored_calls(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE point_pair AS (x integer, y text);
                CREATE DOMAIN positive_pair AS point_pair CHECK ((VALUE).x > 0);
                CREATE FUNCTION pair_value(a int) RETURNS positive_pair LANGUAGE sql AS
                    $$ SELECT ROW(a, 'pair')::positive_pair $$;
                CREATE TABLE points(id int PRIMARY KEY, vals positive_pair[]);
                CREATE VIEW point_values AS
                    SELECT p.id, u.x, u.y, u AS pair, f AS projected
                    FROM points p CROSS JOIN LATERAL unnest(p.vals) u
                    CROSS JOIN LATERAL pair_value(u.x) f;
                INSERT INTO points VALUES
                    (1, ARRAY[ROW(1,'old')::positive_pair]),
                    (2, ARRAY[ROW(2,'removed')::positive_pair]),
                    (3, ARRAY[ROW(3,'unchanged')::positive_pair]);",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE points SET vals = ARRAY[ROW(7,'updated')::positive_pair] WHERE id=1;
                DELETE FROM points WHERE id=2;
                INSERT INTO points VALUES (4, ARRAY[ROW(9,'added')::positive_pair]);
                CREATE VIEW record_values AS
                    SELECT a,b FROM unnest(ARRAY[ROW(7,8)]) AS t(a int,b int);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT id,x,y,(pair).x AS stored,(projected).x AS expanded,
                    pg_typeof(pair)::text AS value_type,pg_typeof(projected)::text AS routine_type
                 FROM point_values ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            assert!(db.sql("SELECT * FROM pair_value(-1)", &[]).is_err());
            let extra = db
                .sql(
                    "SELECT to_regclass('record_values') IS NOT NULL AS present",
                    &[],
                )
                .unwrap()
                .rows;
            let record = (extra[0]["present"] == Value::Bool(true))
                .then(|| db.sql("SELECT * FROM record_values", &[]).unwrap().rows);
            (rows, record)
        },
    );
    // Retained composite attributes can be slices of the original tuple.
    let text = |value: &Value| format_postgres_text(value, &ColumnType::Text, None).unwrap();
    let integer = |value: &Value| format_postgres_text(value, &ColumnType::Integer, None).unwrap();
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(text(&before.0[0]["y"]), "old");
    assert_eq!(text(&before.0[1]["y"]), "removed");
    assert_eq!(before.0[2], after.0[1]);
    for (row, x, y) in [
        (&after.0[0], 7, "updated"),
        (&after.0[1], 3, "unchanged"),
        (&after.0[2], 9, "added"),
    ] {
        assert_eq!(integer(&row["x"]), x.to_string());
        assert_eq!(integer(&row["stored"]), x.to_string());
        assert_eq!(integer(&row["expanded"]), x.to_string());
        assert_eq!(text(&row["y"]), y);
        assert_eq!(row["value_type"], Value::Str("positive_pair".into()));
        assert_eq!(row["routine_type"], row["value_type"]);
    }
    assert!(before.1.is_none());
    let rows = after.1.unwrap();
    assert_eq!(rows[0]["a"], Value::Int(7));
    assert_eq!(rows[0]["b"], Value::Int(8));
}
