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
                 CREATE TABLE population(id integer, amount integer);
                 CREATE TABLE subpopulation() INHERITS (population);
                 INSERT INTO population VALUES (1,100),(2,200);
                 INSERT INTO subpopulation VALUES (10,300),(20,400);
                 ANALYZE population",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE SELECT ON sample_progress FROM initial_reader;
                 GRANT SELECT ON sample_progress TO later_reader;
                 UPDATE ONLY population SET id=3, amount=900 WHERE id=2;
                 DELETE FROM subpopulation WHERE id=10;
                 INSERT INTO subpopulation VALUES (30,500);
                 ANALYZE ONLY population(id), subpopulation",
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
            let distributions = db.sql(
                "SELECT tablename,attname,inherited,histogram_bounds::text AS bounds FROM pg_catalog.pg_stats
                 WHERE schemaname='public' AND tablename IN ('population','subpopulation')
                 ORDER BY tablename,attname,inherited",
                &[],
            ).unwrap().rows;
            let bounds = distributions
                .into_iter()
                .map(|row| row["bounds"].clone())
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
                Value::Str("{100,200}".into()),
                Value::Str("{100,200,300,400}".into()),
                Value::Str("{1,2}".into()),
                Value::Str("{1,2,10,20}".into()),
                Value::Str("{300,400}".into()),
                Value::Str("{10,20}".into()),
            ]
        )
    );
    assert_eq!(
        changed,
        (
            Value::Bool(false),
            Value::Bool(true),
            vec![
                Value::Str("{100,200}".into()),
                Value::Str("{100,200,300,400}".into()),
                Value::Str("{1,3}".into()),
                Value::Str("{1,3,20,30}".into()),
                Value::Str("{400,500}".into()),
                Value::Str("{20,30}".into()),
            ]
        )
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_partial_index_statistics(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE samples(id integer, active boolean);
                INSERT INTO samples VALUES (1,true),(2,false),(3,true),(4,true);
                CREATE INDEX times_two ON samples ((id*2)) WHERE active;
                CREATE INDEX times_three ON samples ((id*3)) WHERE active;
                CREATE INDEX complete_keys ON samples (id);
                ANALYZE samples",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX times_three; ALTER INDEX times_two RENAME TO doubled;
                UPDATE samples SET id=6 WHERE id=4; ANALYZE samples;
                ALTER TABLE doubled RENAME COLUMN expr TO distance;
                CREATE INDEX times_three ON samples ((id+9))",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db.sql("SELECT tablename, attname, histogram_bounds::text AS bounds FROM pg_catalog.pg_stats
                WHERE tablename IN ('times_two','times_three','doubled','complete_keys') ORDER BY tablename", &[]).unwrap();
            let bounds = result
                .rows
                .iter()
                .map(|row| {
                    (
                        row["tablename"].clone(),
                        row["attname"].clone(),
                        row["bounds"].clone(),
                    )
                })
                .collect::<Vec<_>>();
            let rows = db.sql("SELECT reltuples::bigint AS n FROM pg_catalog.pg_class WHERE oid='complete_keys'::regclass", &[]).unwrap().rows;
            (bounds, rows[0]["n"].clone())
        },
    );
    let entry = |name: &str, attribute: &str, bounds: &str| {
        (
            Value::Str(name.into()),
            Value::Str(attribute.into()),
            Value::Str(bounds.into()),
        )
    };
    assert_eq!(
        initial,
        (
            vec![
                entry("times_three", "expr", "{3,9,12}"),
                entry("times_two", "expr", "{2,6,8}")
            ],
            Value::Int(4)
        )
    );
    assert_eq!(
        changed,
        (
            vec![entry("doubled", "distance", "{2,6,12}")],
            Value::Int(4)
        )
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_statistics_wait_for_change_threshold(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE docs(id integer PRIMARY KEY, body text, touched integer);
                INSERT INTO docs SELECT i, repeat('x', 32000), 0 FROM generate_series(1,4) AS g(i);
                ANALYZE docs",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                UPDATE docs SET touched = touched + 1 WHERE id = 2;
                DELETE FROM docs WHERE id=3;
                INSERT INTO docs VALUES(5,'added',0);
                COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT id, length(body), touched FROM docs ORDER BY id",
                    &[],
                )
                .unwrap();
            let state = db.measured_relation_size("public.docs").unwrap().unwrap();
            assert!(!state.due(
                false,
                u64::MAX,
                crate::statistics::value_size::FORMAT_VERSION
            ));
            (state.dirty(), rows.rows)
        },
    );
    assert!(!initial.0);
    assert!(changed.0);
    assert_eq!(initial.1.len(), 4);
    assert_eq!(changed.1.len(), 4);
    assert_eq!(initial.1[0], changed.1[0]);
    assert_eq!(changed.1[1]["touched"], Value::Int(1));
    assert_eq!(changed.1[2]["id"], Value::Int(4));
    assert_eq!(changed.1[3]["id"], Value::Int(5));
}
