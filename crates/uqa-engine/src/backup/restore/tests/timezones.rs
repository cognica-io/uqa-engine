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
fn time_zone_catalog_grants_and_converted_values_survive_incremental_restore(
    #[case] provider: Provider,
) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE TABLE zone_events (id integer PRIMARY KEY, instant timestamptz, wall timetz);
                 INSERT INTO zone_events VALUES (1, '2026-01-01 12:00 IST', '12:00 IST');
                 CREATE VIEW saved_zone_events AS
                   SELECT e.id, (e.instant AT TIME ZONE 'UTC')::text AS instant,
                          e.wall::text AS wall, a.utc_offset::text AS session_offset
                   FROM zone_events e CROSS JOIN pg_catalog.pg_timezone_abbrevs a
                   WHERE a.abbrev='IST'", &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SET timezone_abbreviations='India';
                 INSERT INTO zone_events VALUES (2, '2026-01-01 12:00 IST', '12:00 IST');
                 RESET timezone_abbreviations;
                 REVOKE SELECT ON pg_catalog.pg_timezone_names FROM PUBLIC",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql(
                "SELECT v.*, has_table_privilege('public','pg_catalog.pg_timezone_names','SELECT') AS can_read_names
                 FROM saved_zone_events v ORDER BY id",
                &[],
            ).unwrap().rows
        },
    );
    assert_eq!(before.len(), 1);
    assert_eq!(after.len(), 2);
    assert_eq!(before[0]["can_read_names"], Value::Bool(true));
    for row in &after {
        assert_eq!(row["can_read_names"], Value::Bool(false));
        assert_eq!(row["session_offset"], Value::Str("02:00:00".into()));
    }
    assert_eq!(before[0]["instant"], after[0]["instant"]);
    assert_eq!(before[0]["wall"], after[0]["wall"]);
    assert_eq!(
        after[0]["instant"],
        Value::Str("2026-01-01 10:00:00".into())
    );
    assert_eq!(after[0]["wall"], Value::Str("12:00:00+02".into()));
    assert_eq!(
        after[1]["instant"],
        Value::Str("2026-01-01 06:30:00".into())
    );
    assert_eq!(after[1]["wall"], Value::Str("12:00:00+05:30".into()));
}
