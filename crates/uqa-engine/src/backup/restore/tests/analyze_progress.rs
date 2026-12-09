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
fn restore_analyze_view_grants_and_inherited_statistics(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE initial_reader; CREATE ROLE later_reader;
                 CREATE VIEW sample_progress AS
                   SELECT relid,phase,sample_blks_total,child_tables_done
                     FROM pg_catalog.pg_stat_progress_analyze WHERE pid=pg_backend_pid();
                 GRANT SELECT ON sample_progress TO initial_reader;
                 CREATE TABLE population(id integer);
                 CREATE TABLE subpopulation() INHERITS (population);
                 INSERT INTO population VALUES (1),(2);
                 INSERT INTO subpopulation VALUES (10),(20);
                 ANALYZE ONLY population",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE SELECT ON sample_progress FROM initial_reader;
                 GRANT SELECT ON sample_progress TO later_reader;
                 UPDATE ONLY population SET id=3 WHERE id=2;
                 DELETE FROM subpopulation WHERE id=10;
                 INSERT INTO subpopulation VALUES (30);
                 ANALYZE ONLY population",
                &[],
            )
            .unwrap();
        },
        |db| {
            assert!(db
                .sql("SELECT * FROM sample_progress", &[])
                .unwrap()
                .rows
                .is_empty());
            let privileges = db.sql(
                "SELECT has_table_privilege('initial_reader','sample_progress','SELECT') AS first_role,
                        has_table_privilege('later_reader','sample_progress','SELECT') AS second_role",
                &[],
            ).unwrap().rows;
            let distributions = db
                .sql(
                    "SELECT inherited, histogram_bounds::text AS bounds FROM pg_catalog.pg_stats
                  WHERE schemaname='public' AND tablename='population' AND attname='id'
                  ORDER BY inherited",
                    &[],
                )
                .unwrap()
                .rows;
            let bounds = distributions
                .iter()
                .map(|row| (row["inherited"].clone(), row["bounds"].clone()))
                .collect::<Vec<_>>();
            (
                privileges[0]["first_role"].clone(),
                privileges[0]["second_role"].clone(),
                bounds,
            )
        },
    );
    assert_eq!(
        initial,
        (
            Value::Bool(true),
            Value::Bool(false),
            vec![
                (Value::Bool(false), Value::Str("{1,2}".into())),
                (Value::Bool(true), Value::Str("{1,2,10,20}".into())),
            ]
        )
    );
    assert_eq!(
        changed,
        (
            Value::Bool(false),
            Value::Bool(true),
            vec![
                (Value::Bool(false), Value::Str("{1,3}".into())),
                (Value::Bool(true), Value::Str("{1,3,20,30}".into())),
            ]
        )
    );
}
