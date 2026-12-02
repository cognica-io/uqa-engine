//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 metadata, aggregate, extension, privilege, group, and statistics catalogs.

use super::*;
use crate::pg18_oracle;

const ORACLE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/parity/pg18/pg_catalog_metadata_and_statistics_oracle.expected.json"
));

// The inheritance cases create both tables in one transaction so pg_stats observes each explicit ANALYZE before background maintenance can see the child.
#[test]
fn pg18_metadata_and_statistics_catalogs_match_oracle_across_providers() {
    for provider in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog_oracle.db");
        let engine = crate::open_test_provider(provider, &path);
        pg18_oracle::verify(&engine, ORACLE);
    }
}

#[test]
fn pg_statistic_and_pg_stats_follow_transaction_isolation_and_persist_across_reopen() {
    for provider in 1..4 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statistics_visibility.db");
        let writer = crate::open_test_provider(provider, &path);
        let reader = writer.new_session().unwrap();

        writer
            .sql(
                "CREATE TABLE stats_iso (id INTEGER, label TEXT);
                 INSERT INTO stats_iso VALUES (1, 'a'), (1, 'a'), (1, 'a'), (2, 'b');",
                &[],
            )
            .unwrap();
        // Before ANALYZE, pg_statistic and pg_stats contain no rows for the table.
        assert_eq!(
            writer
                .sql(
                    "SELECT count(*) AS n FROM pg_catalog.pg_statistic WHERE starelid = 'stats_iso'::regclass",
                    &[],
                )
                .unwrap()
                .rows[0]["n"],
            Value::Int(0)
        );

        writer.sql("ANALYZE stats_iso", &[]).unwrap();
        assert_eq!(
            reader
                .sql(
                    "SELECT count(*) AS n FROM pg_catalog.pg_stats WHERE tablename = 'stats_iso'",
                    &[],
                )
                .unwrap()
                .rows[0]["n"],
            Value::Int(2)
        );

        // Uncommitted ANALYZE stays private to the writer session and restores on rollback.
        writer
            .sql(
                "BEGIN;
                 INSERT INTO stats_iso VALUES (3, 'c'), (4, 'd'), (5, 'e'), (6, 'f');
                 ANALYZE stats_iso;",
                &[],
            )
            .unwrap();
        let writer_distinct = writer
            .sql(
                "SELECT n_distinct FROM pg_catalog.pg_stats WHERE tablename = 'stats_iso' AND attname = 'id'",
                &[],
            )
            .unwrap()
            .rows[0]["n_distinct"]
            .clone();
        let reader_distinct = reader
            .sql(
                "SELECT n_distinct FROM pg_catalog.pg_stats WHERE tablename = 'stats_iso' AND attname = 'id'",
                &[],
            )
            .unwrap()
            .rows[0]["n_distinct"]
            .clone();
        assert_ne!(writer_distinct, reader_distinct, "provider {provider}");

        writer.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(
            writer
                .sql(
                    "SELECT n_distinct FROM pg_catalog.pg_stats WHERE tablename = 'stats_iso' AND attname = 'id'",
                    &[],
                )
                .unwrap()
                .rows[0]["n_distinct"],
            reader_distinct,
            "provider {provider}"
        );

        // Committed ANALYZE survives database reopen.
        writer
            .sql(
                "BEGIN;
                 INSERT INTO stats_iso VALUES (3, 'c'), (4, 'd'), (5, 'e'), (6, 'f');
                 ANALYZE stats_iso;
                 COMMIT;",
                &[],
            )
            .unwrap();
        drop(reader);
        drop(writer);

        let reopened = crate::open_test_provider(provider, &path);
        assert_eq!(
            reopened
                .sql(
                    "SELECT n_distinct FROM pg_catalog.pg_stats WHERE tablename = 'stats_iso' AND attname = 'id'",
                    &[],
                )
                .unwrap()
                .rows[0]["n_distinct"],
            writer_distinct,
            "provider {provider}"
        );
    }
}

#[test]
fn pg_init_privs_reflects_bootstrap_role_rename() {
    let eng = Engine::new();
    eng.sql(
        "CREATE ROLE admin_helper SUPERUSER;
         SET SESSION AUTHORIZATION admin_helper;
         ALTER ROLE uqa RENAME TO renamed_bootstrap;",
        &[],
    )
    .unwrap();
    let row = eng
        .sql(
            "SELECT initprivs::text AS privs
             FROM pg_catalog.pg_init_privs
             WHERE classoid = 'pg_class'::regclass
               AND objoid = 'pg_catalog.pg_statistic'::regclass",
            &[],
        )
        .unwrap();
    assert_eq!(
        row.rows[0]["privs"],
        Value::Str("{renamed_bootstrap=arwdDxtm/renamed_bootstrap}".into())
    );
}

#[test]
fn pg_statistics_width_mcv_residual_histogram_and_inheritance_persist_across_reopen() {
    for provider in 1..4 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statistics_fidelity.db");
        {
            let engine = crate::open_test_provider(provider, &path);
            engine
                .sql(
                    "CREATE TABLE skew_persist (b boolean, x integer, s text);
                     INSERT INTO skew_persist
                     SELECT i % 2 = 0,
                            CASE WHEN i <= 90 THEN 0 ELSE i - 90 END,
                            CASE WHEN i <= 90 THEN 'a' ELSE repeat('x', 101) END
                     FROM generate_series(1, 100) AS g(i);
                     ANALYZE skew_persist;
                     CREATE TABLE inh_p (id integer);
                     CREATE TABLE inh_c () INHERITS (inh_p);
                     INSERT INTO inh_p VALUES (1), (2);
                     INSERT INTO inh_c VALUES (10), (20), (30);
                     ANALYZE ONLY inh_p;",
                    &[],
                )
                .unwrap();
        }

        let reopened = crate::open_test_provider(provider, &path);
        let skew = reopened
            .sql(
                "SELECT attname, avg_width, most_common_vals::text AS mcv, most_common_freqs::text AS freqs, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename = 'skew_persist'
                 ORDER BY attname",
                &[],
            )
            .unwrap();
        assert_eq!(skew.rows.len(), 3, "provider {provider}");
        assert_eq!(skew.rows[0]["attname"], Value::Str("b".into()));
        assert_eq!(skew.rows[0]["avg_width"], Value::Int(1));
        assert_eq!(skew.rows[0]["mcv"], Value::Str("{f,t}".into()));
        assert_eq!(skew.rows[0]["freqs"], Value::Str("{0.5,0.5}".into()));
        assert_eq!(skew.rows[0]["hist"], Value::Null);

        assert_eq!(skew.rows[1]["attname"], Value::Str("s".into()));
        assert_eq!(skew.rows[1]["avg_width"], Value::Int(12));
        assert_eq!(skew.rows[1]["freqs"], Value::Str("{0.9,0.1}".into()));
        assert_eq!(skew.rows[1]["hist"], Value::Null);

        assert_eq!(skew.rows[2]["attname"], Value::Str("x".into()));
        assert_eq!(skew.rows[2]["avg_width"], Value::Int(4));
        assert_eq!(skew.rows[2]["mcv"], Value::Str("{0}".into()));
        assert_eq!(skew.rows[2]["freqs"], Value::Str("{0.9}".into()));
        assert_eq!(
            skew.rows[2]["hist"],
            Value::Str("{1,2,3,4,5,6,7,8,9,10}".into())
        );

        let inh = reopened
            .sql(
                "SELECT inherited, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename = 'inh_p' AND attname = 'id'
                 ORDER BY inherited",
                &[],
            )
            .unwrap();
        assert_eq!(inh.rows.len(), 2, "provider {provider}");
        assert_eq!(inh.rows[0]["inherited"], Value::Bool(false));
        assert_eq!(inh.rows[0]["hist"], Value::Str("{1,2}".into()));
        assert_eq!(inh.rows[1]["inherited"], Value::Bool(true));
        assert_eq!(inh.rows[1]["hist"], Value::Str("{1,2,10,20,30}".into()));

        // Dropping the child without re-analyzing preserves the collected populations instead of re-inferring from child existence.
        reopened.sql("DROP TABLE inh_c", &[]).unwrap();
        let after_drop = reopened
            .sql(
                "SELECT inherited, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename = 'inh_p' AND attname = 'id'
                 ORDER BY inherited",
                &[],
            )
            .unwrap();
        assert_eq!(after_drop.rows.len(), 2, "provider {provider}");
        assert_eq!(after_drop.rows[0]["inherited"], Value::Bool(false));
        assert_eq!(after_drop.rows[1]["inherited"], Value::Bool(true));

        reopened.sql("ANALYZE inh_p", &[]).unwrap();
        let after_reanalyze = reopened
            .sql(
                "SELECT inherited, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename = 'inh_p' AND attname = 'id'
                 ORDER BY inherited",
                &[],
            )
            .unwrap();
        assert_eq!(after_reanalyze.rows.len(), 1, "provider {provider}");
        assert_eq!(after_reanalyze.rows[0]["inherited"], Value::Bool(false));
        assert_eq!(after_reanalyze.rows[0]["hist"], Value::Str("{1,2}".into()));
    }
}

#[test]
fn pg18_xid_statistics_record_mcv_equality_operator_without_histogram() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE xid_stats (const_xid xid, distinct_xid xid)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO xid_stats VALUES
             ('100'::xid, '10'::xid),
             ('100'::xid, '20'::xid),
             ('100'::xid, '30'::xid),
             ('100'::xid, '40'::xid)",
            &[],
        )
        .unwrap();
    engine.sql("ANALYZE xid_stats", &[]).unwrap();

    let stat_rows = engine
        .sql(
            "SELECT a.attname, s.stakind1, s.staop1, s.stakind2, s.staop2
             FROM pg_catalog.pg_statistic s
             JOIN pg_catalog.pg_class c ON c.oid = s.starelid
             JOIN pg_catalog.pg_attribute a ON a.attrelid = s.starelid AND a.attnum = s.staattnum
             WHERE c.relname = 'xid_stats'
             ORDER BY a.attnum",
            &[],
        )
        .unwrap();
    assert_eq!(stat_rows.rows.len(), 2);
    assert_eq!(stat_rows.rows[0]["attname"], Value::Str("const_xid".into()));
    assert_eq!(stat_rows.rows[0]["stakind1"], Value::Int(1));
    assert_eq!(stat_rows.rows[0]["staop1"], Value::Int(352));
    assert_eq!(stat_rows.rows[0]["stakind2"], Value::Int(0));
    assert_eq!(stat_rows.rows[0]["staop2"], Value::Int(0));

    assert_eq!(
        stat_rows.rows[1]["attname"],
        Value::Str("distinct_xid".into())
    );
    assert_eq!(stat_rows.rows[1]["stakind1"], Value::Int(0));
    assert_eq!(stat_rows.rows[1]["staop1"], Value::Int(0));
    assert_eq!(stat_rows.rows[1]["stakind2"], Value::Int(0));

    let view_rows = engine
        .sql(
            "SELECT attname, n_distinct, most_common_vals::text AS mcv, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'xid_stats'
             ORDER BY attname",
            &[],
        )
        .unwrap();
    assert_eq!(view_rows.rows.len(), 2);
    assert_eq!(view_rows.rows[0]["attname"], Value::Str("const_xid".into()));
    assert_eq!(view_rows.rows[0]["mcv"], Value::Str("{100}".into()));
    assert_eq!(view_rows.rows[0]["hist"], Value::Null);

    assert_eq!(
        view_rows.rows[1]["attname"],
        Value::Str("distinct_xid".into())
    );
    assert_eq!(view_rows.rows[1]["n_distinct"], Value::Float(-1.0));
    assert_eq!(view_rows.rows[1]["mcv"], Value::Null);
    assert_eq!(view_rows.rows[1]["hist"], Value::Null);
}
