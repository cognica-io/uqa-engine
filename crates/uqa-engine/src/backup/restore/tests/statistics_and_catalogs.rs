//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{capture, prepare, providers::destination, repository, retire_ancestor};
use crate::{backup::RestoreOptions, tests::providers::Provider, Engine};
use uqa_core::Value;
use uqa_storage::read_control::StorageReadControl;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_key_value(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restore_preserve_statistics_and_catalog_metadata(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    source
        .sql(
            "CREATE TABLE stable_t (id integer);
             INSERT INTO stable_t VALUES (1), (2), (3);
             ANALYZE stable_t;
             CREATE TABLE num_t (v numeric);
             INSERT INTO num_t VALUES (1), (2), (3);
             ANALYZE num_t;
             CREATE TABLE inh_p (id integer);
             CREATE TABLE inh_c () INHERITS (inh_p);
             INSERT INTO inh_p VALUES (1), (2);
             INSERT INTO inh_c VALUES (10), (20), (30);
             ANALYZE inh_p;
             CREATE TABLE part_p (id integer) PARTITION BY RANGE (id);
             CREATE TABLE part_c PARTITION OF part_p FOR VALUES FROM (0) TO (100);
             INSERT INTO part_p VALUES (1), (2), (3);
             ANALYZE part_p;
             CREATE ROLE grp_team NOLOGIN;
             CREATE ROLE grp_member LOGIN;
             GRANT grp_team TO grp_member;",
            &[],
        )
        .unwrap();
    let full = capture(&source, &repository, None);

    // Mutate statistics (including emptying inheritance/partition hierarchies without TRUNCATE),
    // system catalog ACLs, and group membership before taking an incremental backup.
    source
        .sql(
            "DELETE FROM ONLY inh_p;
             DELETE FROM inh_c;
             ANALYZE inh_p;
             DELETE FROM part_p;
             ANALYZE part_p;
             REVOKE SELECT ON pg_catalog.pg_aggregate FROM PUBLIC;
             GRANT SELECT ON pg_catalog.pg_statistic TO grp_member;
             REVOKE grp_team FROM grp_member;",
            &[],
        )
        .unwrap();
    let incremental = capture(&source, &repository, Some(full.backup()));
    drop(source);

    // First verify the full backup, then retire the full backup so the incremental backup is
    // restored standalone without its parent manifest.
    for (index, is_incremental) in [(0, false), (1, true)] {
        let control = StorageReadControl::with_limit(32 << 20);
        let root = if is_incremental {
            retire_ancestor(&repository, full, &control);
            incremental
        } else {
            full
        };
        let mut job = Engine::new()
            .begin_restore(
                &repository,
                root.backup(),
                destination(
                    provider,
                    &directory.path().join(format!("restored-{index}")),
                ),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();

        // Persistent providers must keep _column_stats.mcv_frequencies as pure JSON arrays
        // while storing extended metadata separately under uqa.statistics.extensions.v1:<table>.
        if let Some(catalog) = restored.storage.catalog.as_ref() {
            for table_name in [
                "public.stable_t",
                "public.num_t",
                "public.inh_p",
                "public.part_p",
            ] {
                for row in catalog.load_column_stats(table_name).unwrap() {
                    assert!(
                        row.mcv_frequencies_json.starts_with('['),
                        "{provider:?} {table_name}.{} expected plain array mcv_frequencies, got {}",
                        row.column_name,
                        row.mcv_frequencies_json
                    );
                }
            }
            let ext_key =
                uqa_planner::stored_column_statistics::extensions_metadata_key("public.inh_p");
            assert!(
                catalog.get_metadata(&ext_key).unwrap().is_some(),
                "{provider:?} missing decoupled statistics extensions for public.inh_p"
            );
        }

        // Untouched table statistics (reused from parent in incremental backup) and numeric histogram survive.
        let stable_rows = restored
            .sql(
                "SELECT tablename, inherited, avg_width, n_distinct, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename IN ('stable_t', 'num_t')
                 ORDER BY tablename",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(stable_rows.len(), 2);
        assert_eq!(stable_rows[0]["tablename"], Value::Str("num_t".into()));
        assert_eq!(stable_rows[0]["avg_width"], Value::Int(5));
        assert_eq!(stable_rows[0]["hist"], Value::Str("{1,2,3}".into()));
        assert_eq!(stable_rows[1]["tablename"], Value::Str("stable_t".into()));
        assert_eq!(stable_rows[1]["avg_width"], Value::Int(4));
        assert_eq!(stable_rows[1]["hist"], Value::Str("{1,2,3}".into()));

        // Both inherited and local distributions survive; incremental also records 0 observed rows.
        assert_eq!(
            restored.column_stats("inh_p").unwrap()["id"].row_count,
            if is_incremental { 0 } else { 5 }
        );
        assert_eq!(
            restored.column_stats("part_p").unwrap()["id"].row_count,
            if is_incremental { 0 } else { 3 }
        );
        let inh_rows = restored
            .sql(
                "SELECT tablename, inherited, avg_width, n_distinct, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename IN ('inh_p', 'part_p') AND attname = 'id'
                 ORDER BY tablename, inherited",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(
            inh_rows.len(),
            3,
            "{provider:?} inc={is_incremental}: {inh_rows:?}"
        );
        assert_eq!(inh_rows[0]["tablename"], Value::Str("inh_p".into()));
        assert_eq!(inh_rows[0]["inherited"], Value::Bool(false));
        assert_eq!(inh_rows[0]["hist"], Value::Str("{1,2}".into()));
        assert_eq!(inh_rows[1]["tablename"], Value::Str("inh_p".into()));
        assert_eq!(inh_rows[1]["inherited"], Value::Bool(true));
        assert_eq!(inh_rows[1]["hist"], Value::Str("{1,2,10,20,30}".into()));
        assert_eq!(inh_rows[2]["tablename"], Value::Str("part_p".into()));
        assert_eq!(inh_rows[2]["inherited"], Value::Bool(true));
        assert_eq!(inh_rows[2]["hist"], Value::Str("{1,2,3}".into()));

        // pg_group reflects full vs incremental membership.
        let group_members = restored
            .sql(
                "SELECT cardinality(grolist) AS n FROM pg_catalog.pg_group WHERE groname = 'grp_team'",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(group_members.len(), 1);
        assert_eq!(
            group_members[0]["n"],
            Value::Int(i64::from(!is_incremental))
        );

        // pg_init_privs stays immutable at bootstrap ACLs while live pg_class.relacl reflects overrides.
        let privs = restored
            .sql(
                "SELECT p.initprivs::text AS initprivs, c.relacl::text AS relacl
                 FROM pg_catalog.pg_init_privs p
                 JOIN pg_catalog.pg_class c ON c.oid = p.objoid
                 WHERE p.classoid = 'pg_class'::regclass
                   AND p.objoid = 'pg_catalog.pg_aggregate'::regclass",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(privs.len(), 1);
        let Value::Str(init_acl) = &privs[0]["initprivs"] else {
            panic!("expected text initprivs: {:?}", privs[0]["initprivs"]);
        };
        let Value::Str(live_acl) = &privs[0]["relacl"] else {
            panic!("expected text relacl: {:?}", privs[0]["relacl"]);
        };
        assert!(
            init_acl.contains("=r/"),
            "initprivs lost PUBLIC read: {init_acl}"
        );
        assert_eq!(
            live_acl.contains("=r/"),
            !is_incremental,
            "relacl: {live_acl}"
        );

        // Non-superuser privilege checks reflect full vs incremental ACL overrides.
        restored.sql("SET ROLE grp_member", &[]).unwrap();
        let agg_result = restored.sql("SELECT count(*) FROM pg_catalog.pg_aggregate", &[]);
        let stat_result = restored.sql("SELECT count(*) FROM pg_catalog.pg_statistic", &[]);
        if is_incremental {
            assert_eq!(agg_result.unwrap_err().sqlstate(), Some("42501"));
            assert!(stat_result.is_ok());
        } else {
            assert!(agg_result.is_ok());
            assert_eq!(stat_result.unwrap_err().sqlstate(), Some("42501"));
        }
        restored.sql("RESET ROLE", &[]).unwrap();

        drop((restored, job));
        assert_eq!(control.memory().used(), 0);
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_key_value(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn correlation_stats_follow_each_population_across_restore(#[case] provider: Provider) {
    let (before, after) = super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE ordersample(id integer PRIMARY KEY,k int,d int);
            CREATE TABLE ordersample_child() INHERITS(ordersample);
            CREATE INDEX ordersample_idx ON ordersample ((-k));
            INSERT INTO ordersample VALUES (1,9,1),(2,NULL,1),(3,4,1),(4,NULL,1),(5,7,1);
            INSERT INTO ordersample_child VALUES (6,8,1),(7,9,1);
            ANALYZE ordersample",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE ordersample SET k=k+2 WHERE id=1;
            DELETE FROM ordersample WHERE id=4;
            INSERT INTO ordersample VALUES (8,3,1);
            ANALYZE ordersample",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT tablename,attname,inherited,correlation FROM pg_stats
            WHERE tablename IN ('ordersample','ordersample_idx') ORDER BY 1,2,3",
                    &[],
                )
                .unwrap()
                .rows;
            let slots=db.sql("SELECT stakind2,staop2='<(integer,integer)'::regoperator AS ordered
            FROM pg_statistic WHERE starelid='ordersample'::regclass AND NOT stainherit ORDER BY staattnum",&[]).unwrap().rows;
            assert_eq!(slots.len(), 3);
            for row in slots {
                assert_eq!(row["stakind2"], Value::Int(3));
                assert_eq!(row["ordered"], Value::Bool(true));
            }
            rows.into_iter()
                .map(|row| row["correlation"].clone())
                .collect::<Vec<_>>()
        },
    );
    // PostgreSQL ranks equal keys by their retained sample positions.
    // The child contributes to inherited statistics and the index sees only local rows.
    let numbers = |ranks: [f32; 7]| ranks.map(|rank| Value::Float(f64::from(rank)));
    assert_eq!(before, numbers([1., 1., 1., 1., -0.5, 0.4, 0.5]));
    assert_eq!(
        after,
        numbers([1., 1., 0.4, 0.678_571_4, -0.2, 0.371_428_58, 0.2])
    );
}
