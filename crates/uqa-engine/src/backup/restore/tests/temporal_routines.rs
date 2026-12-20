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
fn temporal_routines_preserve_bindings_and_instants(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE clock_events(id int PRIMARY KEY, local_time timestamp, raw text,
                CONSTRAINT on_day CHECK (date_bin('1 day',local_time,timestamp '2000-01-01')=to_date(raw,'YYYY-MM-DD')::timestamp));
                CREATE INDEX clock_bucket ON clock_events(date_bin('1 hour',local_time,timestamp '2000-01-01'));
                CREATE VIEW clock_summary AS SELECT id,date_bin('15 min',local_time,timestamp '2000-01-01 00:05') AS plain,
                    date_bin('15 min',to_timestamp(raw,'YYYY-MM-DD HH24:MI TZH:TZM'),timestamptz '2000-01-01 00:05 +00') AS zoned FROM clock_events;
                INSERT INTO clock_events VALUES (1,'2024-02-29 12:37:03','2024-02-29 12:37 +05:30'),
                    (2,'1999-12-31 23:50','1999-12-31 23:50 -04:00'),(3,'2000-01-01 00:01','2000-01-01 00:01 +00:00')",&[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE clock_events SET raw='2024-02-29 12:37 -00:45' WHERE id=1;
                DELETE FROM clock_events WHERE id=2;
                INSERT INTO clock_events VALUES (4,'2024-03-10 03:10','2024-03-10 03:10 -04:00')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows=db.sql("SELECT id,plain::text AS plain,zoned::text AS zoned FROM clock_summary ORDER BY id",&[]).unwrap().rows;
            let found=db.sql("SELECT id FROM clock_events WHERE date_bin('1 hour', local_time, timestamp '2000-01-01')=timestamp '2000-01-01'",&[]).unwrap();
            assert_eq!(found.rows.len(), 1);
            assert_eq!(found.rows[0]["id"], Value::Int(3));
            db.sql("BEGIN", &[]).unwrap();
            let invalid = db
                .sql(
                    "INSERT INTO clock_events VALUES (5,'2024-06-14','2024-06-15 16:50 +00:00')",
                    &[],
                )
                .unwrap_err();
            assert_eq!(invalid.sqlstate(), Some("23514"), "{invalid}");
            db.sql("ROLLBACK", &[]).unwrap();
            rows
        },
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(
        before[0]["zoned"],
        Value::Str("2024-02-29 07:05:00+00".into())
    );
    assert_eq!(
        after[0]["zoned"],
        Value::Str("2024-02-29 13:20:00+00".into())
    );
    assert_eq!(before[0]["plain"], after[0]["plain"]);
    assert_eq!(before[2], after[1]);
    assert_eq!(after[2]["id"], Value::Int(4));
}
