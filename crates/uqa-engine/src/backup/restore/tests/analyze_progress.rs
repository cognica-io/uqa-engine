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
fn rolled_back_analysis_keeps_the_surviving_physical_measurements(#[case] provider: Provider) {
    let observe = |db: &crate::Engine| {
        let active = db
            .sql("SELECT count(*)::int AS n FROM samples WHERE active", &[])
            .unwrap();
        let sizes = db
            .sql(
                "SELECT reltuples::int AS n FROM pg_catalog.pg_class
             WHERE relname IN ('samples','samples_pkey','live_idx') ORDER BY relname",
                &[],
            )
            .unwrap();
        let mut state = vec![active.rows[0]["n"].clone()];
        state.extend(sizes.rows.iter().map(|row| row["n"].clone()));
        state
    };
    let expected = |values: [i64; 4]| values.map(Value::Int);
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.drive_statistics_manually();
            db.sql(
                "CREATE TABLE samples(id int PRIMARY KEY, active boolean NOT NULL);
                 CREATE INDEX live_idx ON samples (id) WHERE active;
                 INSERT INTO samples VALUES (1,true),(2,false),(3,false);
                 ANALYZE samples",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), expected([1, 1, 3, 3]));
            db.sql(
                "BEGIN; SAVEPOINT prior; UPDATE samples SET active=true;
                 ANALYZE samples; ROLLBACK TO prior; COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN; INSERT INTO samples VALUES (4,true); ANALYZE samples; ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), expected([1, 2, 4, 4]));
            db.sql(
                "BEGIN; DROP INDEX live_idx; CREATE INDEX live_idx ON samples (id) WHERE id>0;
                 ANALYZE samples",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), expected([1, 3, 3, 3]));
            db.sql("ROLLBACK", &[]).unwrap();
        },
        observe,
    );
    assert_eq!(initial, expected([1, 3, 3, 3]));
    assert_eq!(changed, expected([1, 2, 3, 3]));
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
    use super::providers::{compare_live_and_restored, Observation};

    let (initial, changed) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE TABLE docs(id integer PRIMARY KEY, body text, touched integer);
                INSERT INTO docs SELECT i, repeat('x', 32000), 0 FROM generate_series(1,4) AS g(i);
                CREATE TABLE retired(id integer);
                INSERT INTO retired VALUES (1),(2);
                ANALYZE retired;
                ANALYZE docs",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "BEGIN;
                UPDATE docs SET touched = touched + 1 WHERE id = 2;
                DELETE FROM docs WHERE id=3;
                INSERT INTO docs VALUES(5,'added',0);
                TRUNCATE retired;
                COMMIT",
                &[],
            )
            .unwrap();
        },
        |db, observation| {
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
            let retired = db
                .measured_relation_size("public.retired")
                .unwrap()
                .unwrap();
            let population = u64::try_from(db.table_doc_ids("retired").unwrap().len()).unwrap();
            // The explicit statistics request refreshes the estimate. Exercise it only after restoring the captured state.
            if observation == Observation::Restored {
                assert_eq!(
                    db.column_stats("retired").unwrap()["id"].row_count,
                    population
                );
            }
            let observed = (
                retired.dirty(),
                retired.invalidates_existing_statistics(),
                population,
            );
            (state.dirty(), rows.rows, observed)
        },
    );
    assert_eq!(initial.2, (false, false, 2));
    assert_eq!(changed.2, (false, true, 0));
    assert!(!initial.0);
    assert!(changed.0);
    assert_eq!(initial.1.len(), 4);
    assert_eq!(changed.1.len(), 4);
    assert_eq!(initial.1[0], changed.1[0]);
    assert_eq!(changed.1[1]["touched"], Value::Int(1));
    assert_eq!(changed.1[2]["id"], Value::Int(4));
    assert_eq!(changed.1[3]["id"], Value::Int(5));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn column_statistics_targets_survive_snapshot_changes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.drive_statistics_manually();
            db.sql(
                "CREATE TABLE samples(id integer, body text, fixed integer, cleared integer, reused integer);
                 ALTER TABLE samples ALTER COLUMN id SET STATISTICS 2,
                     ALTER COLUMN body SET STATISTICS 0,
                     ALTER COLUMN fixed SET STATISTICS 5,
                     ALTER COLUMN cleared SET STATISTICS 3;
                 INSERT INTO samples SELECT i, repeat('a', 32000), i, i, i FROM generate_series(1,40) g(i);
                 ANALYZE samples",
                &[],
            ).unwrap();
            let stats = db.column_stats("samples").unwrap();
            assert!(!stats.contains_key("body"));
            assert_eq!(stats["id"].histogram.len(), 3);
            assert_eq!(stats["fixed"].histogram.len(), 6);
        },
        |db| {
            db.sql(
                "BEGIN;
                 ALTER TABLE samples ALTER COLUMN fixed SET STATISTICS 0;
                 ALTER TABLE samples RENAME COLUMN id TO temporary_name;
                 ROLLBACK;
                 ALTER TABLE samples ALTER COLUMN id SET STATISTICS 0,
                     ALTER COLUMN body SET STATISTICS DEFAULT,
                     ALTER COLUMN cleared SET STATISTICS -1;
                 UPDATE samples SET id=id+100;
                 ALTER TABLE samples RENAME COLUMN id TO previous;
                 ALTER TABLE samples DROP COLUMN reused;
                 ALTER TABLE samples ADD COLUMN reused integer;
                 ALTER TABLE samples ALTER COLUMN reused SET STATISTICS 0;
                 ANALYZE samples;
                 ANALYZE samples(previous)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let values = db
                .sql(
                    "SELECT attname, attstattarget FROM pg_catalog.pg_attribute
                 WHERE attrelid = 'samples'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum",
                    &[],
                )
                .unwrap();
            let stats = db.column_stats("samples").unwrap();
            let name = &values.rows[0]["attname"];
            let Value::Str(first) = name else {
                panic!("unexpected column name {name:?}")
            };
            (
                values
                    .rows
                    .iter()
                    .map(|row| row["attstattarget"].clone())
                    .collect::<Vec<_>>(),
                stats[first.as_str()].histogram.clone(),
                stats["fixed"].histogram.len(),
                stats.contains_key("body"),
                stats.contains_key("reused"),
                stats.contains_key("id"),
            )
        },
    );
    assert_eq!(
        initial.0,
        [
            Value::Int(2),
            Value::Int(0),
            Value::Int(5),
            Value::Int(3),
            Value::Null
        ]
    );
    assert_eq!(
        changed.0,
        [
            Value::Int(0),
            Value::Null,
            Value::Int(5),
            Value::Null,
            Value::Int(0)
        ]
    );
    assert_eq!(initial.1.len(), 3);
    assert_eq!(changed.1, initial.1);
    assert_eq!(initial.2, 6);
    assert_eq!(changed.2, initial.2);
    assert!(!initial.3);
    assert!(changed.3);
    assert!(initial.4 && !changed.4);
    assert!(initial.5 && !changed.5);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn automatic_analyze_parameters_follow_the_table_at_each_snapshot(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.drive_statistics_manually();
            db.sql(
                "CREATE TABLE jobs(i integer) WITH (autovacuum_enabled=false,
                          autovacuum_analyze_threshold=3, autovacuum_analyze_scale_factor=0.25);
                    INSERT INTO jobs SELECT i FROM generate_series(1,4) g(i);
                    ANALYZE jobs",
                &[],
            )
            .unwrap();
        },
        |db| {
            let options = || {
                db.sql(
                    "SELECT reloptions::text AS opts FROM pg_class WHERE oid='jobs'::regclass",
                    &[],
                )
                .unwrap()
                .rows[0]["opts"]
                    .clone()
            };
            let original = options();
            // A BEGIN within the same request continues its implicit transaction.
            db.sql(
                "ALTER TABLE jobs SET (autovacuum_analyze_scale_factor=2.0);
                 BEGIN; ALTER TABLE jobs RESET (autovacuum_analyze_scale_factor); ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(options(), original);
            db.sql(
                "ALTER TABLE jobs SET (autovacuum_analyze_scale_factor=2.0)",
                &[],
            )
            .unwrap();
            let committed = options();
            assert_ne!(committed, original);
            db.sql(
                "BEGIN; ALTER TABLE jobs RESET (autovacuum_analyze_scale_factor); ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(options(), committed);
            db.sql(
                "ALTER TABLE jobs SET (autovacuum_enabled=off);
                    ALTER TABLE jobs RESET(autovacuum_analyze_threshold);
                    ALTER TABLE jobs RENAME TO jobs_archived;
                    CREATE TABLE jobs(i integer) WITH (autovacuum_analyze_threshold=0);
                    ALTER TABLE jobs RESET (autovacuum_analyze_threshold)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT relname,reloptions::text AS opts
                    FROM pg_catalog.pg_class WHERE relname IN ('jobs','jobs_archived')
                    ORDER BY relname",
                &[],
            )
            .unwrap()
            .rows
            .into_iter()
            .map(|row| row["opts"].clone())
            .collect::<Vec<_>>()
        },
    );
    assert_eq!(initial,[Value::Str("{autovacuum_enabled=false,autovacuum_analyze_threshold=3,autovacuum_analyze_scale_factor=0.25}".into())]);
    assert_eq!(
        changed,
        [
            Value::Null,
            Value::Str("{autovacuum_analyze_scale_factor=2.0,autovacuum_enabled=off}".into())
        ]
    );
}
