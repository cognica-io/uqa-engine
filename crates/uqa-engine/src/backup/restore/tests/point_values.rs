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
fn point_values_retain_type_and_coordinates(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE locations(id integer PRIMARY KEY, p point);
                 INSERT INTO locations VALUES (1,point(1,2)), (2,NULL), (3,'(3,4)');
                 CREATE VIEW located AS SELECT id, p, point(id, -1) AS projected FROM locations;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE locations SET p = point(1.25,5) WHERE id=1;
                 DELETE FROM locations WHERE id=2;
                 INSERT INTO locations VALUES (4,'(-2,3)');",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db
                .sql("SELECT id, p, projected FROM located ORDER BY id", &[])
                .unwrap();
            assert_eq!(result.column_types[1], Some(ColumnType::Point));
            assert_eq!(result.column_types[2], Some(ColumnType::Point));
            result.rows
        },
    );
    let text = |value| format_postgres_text(value, &ColumnType::Point, None).unwrap();
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[1]["p"], Value::Null);
    assert_eq!(text(&before[0]["p"]), "(1,2)");
    assert_eq!(text(&after[0]["p"]), "(1.25,5)");
    assert_eq!(before[2], after[1]);
    assert_eq!(after[2]["id"], Value::Int(4));
    assert_eq!(text(&after[2]["p"]), "(-2,3)");
    assert_eq!(text(&after[2]["projected"]), "(4,-1)");
}
