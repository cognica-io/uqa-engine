//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column-statistics visibility follows the caller's transaction and savepoints.

use super::*;
use std::sync::atomic::Ordering;
use uqa_core::Value;

mod extended_statistics;
mod locking;
mod memory_threshold;
mod production;
mod relation_statistics;

impl Engine {
    /// Keep the initial publication and each subsequent analysis at a specified point in the test schedule.
    pub(crate) fn drive_statistics_manually(&self) {
        self.release_automatic_statistics_client();
        self.session
            .statistics_worker
            .store(true, Ordering::Release);
    }

    /// Open the same database backend as the statistics worker at a chosen point in a test.
    pub(crate) fn open_test_maintenance_session(&self) -> Self {
        let provider = self.storage.provider.as_ref().unwrap();
        Self::from_maintenance_session(
            provider.open_session().unwrap(),
            Arc::clone(provider),
            &self.extensions,
            Arc::clone(&self.row_locks),
            Arc::clone(&self.notification_hub),
        )
        .unwrap()
    }
}

fn verify_statistics(provider: crate::tests::providers::Provider, transcript: &str) {
    // Only the ANALYZE commands in the reference may publish statistics between observations.
    let dir = tempfile::tempdir().unwrap();
    let engine = provider.open(&dir.path().join("statistics"));
    engine.drive_statistics_manually();
    crate::tests::pg18_oracle::verify(&engine, transcript);
}

fn sessions(provider: usize) -> (tempfile::TempDir, Engine, Engine) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("statistics.db");
    let writer = match provider {
        0 => Engine::open(&path).unwrap(),
        1 => Engine::from_persistent_provider(Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        2 => Engine::from_persistent_provider(Arc::new(
            uqa_storage_redb::RedbStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!(),
    };
    let reader = writer.new_session().unwrap();
    for engine in [&writer, &reader] {
        engine.drive_statistics_manually();
    }
    writer
        .sql(
            "CREATE TABLE t (v INTEGER); INSERT INTO t VALUES (10); ANALYZE t",
            &[],
        )
        .unwrap();
    (directory, writer, reader)
}

fn persisted_rows(engine: &Engine) -> i64 {
    engine
        .storage
        .catalog
        .as_ref()
        .unwrap()
        .load_column_stats("public.t")
        .unwrap()[0]
        .row_count
}

#[test]
fn column_statistics_are_private_until_commit_and_restore_on_rollback() {
    // PostgreSQL 18.4 keeps pg_statistic changes private and transactional; its separately updated pg_class.reltuples is not evidence of column-statistics publication.
    for provider in 0..3 {
        let (_directory, writer, reader) = sessions(provider);
        writer
            .sql("BEGIN; INSERT INTO t VALUES (20); ANALYZE t", &[])
            .unwrap();
        assert_eq!(persisted_rows(&writer), 2);
        assert_eq!(persisted_rows(&reader), 1);
        assert_eq!(
            reader.column_stats("t").unwrap()["v"].max_value,
            Some(Value::Int(10))
        );
        writer.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(persisted_rows(&writer), 1);
        assert_eq!(
            writer.column_stats("t").unwrap()["v"].max_value,
            Some(Value::Int(10))
        );

        writer
            .sql("BEGIN; INSERT INTO t VALUES (30); ANALYZE t", &[])
            .unwrap();
        assert_eq!(persisted_rows(&reader), 1);
        writer.sql("COMMIT", &[]).unwrap();
        assert_eq!(persisted_rows(&reader), 2);
        assert_eq!(
            reader.column_stats("t").unwrap()["v"].max_value,
            Some(Value::Int(30))
        );
    }
}

#[test]
fn read_only_analysis_commits_and_rolls_back_with_its_catalog_transaction() {
    for provider in 0..3 {
        let (_directory, writer, reader) = sessions(provider);
        writer.sql("INSERT INTO t VALUES (20)", &[]).unwrap();
        reader.sql("BEGIN READ ONLY; ANALYZE t", &[]).unwrap();
        assert_eq!(persisted_rows(&reader), 2);
        assert_eq!(persisted_rows(&writer), 1);
        reader.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(persisted_rows(&reader), 1);
        reader
            .sql("BEGIN READ ONLY; ANALYZE t; COMMIT", &[])
            .unwrap();
        assert_eq!(persisted_rows(&writer), 2);

        writer.sql("INSERT INTO t VALUES (30)", &[]).unwrap();
        reader
            .sql("BEGIN READ ONLY; SAVEPOINT before_analysis; ANALYZE t", &[])
            .unwrap();
        assert_eq!(persisted_rows(&reader), 3);
        reader
            .sql("ROLLBACK TO before_analysis; COMMIT", &[])
            .unwrap();
        assert_eq!(persisted_rows(&writer), 2);

        reader.sql("BEGIN READ ONLY; ANALYZE t", &[]).unwrap();
        let error = reader.sql("INSERT INTO t VALUES (40)", &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("25006"));
        reader.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(persisted_rows(&writer), 2);
    }
}

#[test]
fn read_only_analysis_preserves_write_admission_through_savepoint_completion() {
    for provider in 0..3 {
        for completion in ["release", "rollback", "recover"] {
            let (_directory, writer, reader) = sessions(provider);
            writer.sql("INSERT INTO t VALUES (20)", &[]).unwrap();
            reader
                .sql("BEGIN READ ONLY; SAVEPOINT analyzed; ANALYZE t", &[])
                .unwrap();
            assert_eq!(persisted_rows(&reader), 2);
            if completion == "recover" {
                let error = reader.sql("SELECT 1 / 0", &[]).unwrap_err();
                assert_eq!(error.sqlstate(), Some("22012"));
                assert!(reader.transaction_failed());
            }
            if completion != "release" {
                reader.sql("ROLLBACK TO analyzed", &[]).unwrap();
            }
            reader.sql("RELEASE analyzed", &[]).unwrap();
            assert!(reader.current_transaction_is_read_only());
            reader.sql("COMMIT", &[]).unwrap();
            assert_eq!(
                persisted_rows(&writer),
                if completion == "release" { 2 } else { 1 },
                "provider {provider}, {completion}"
            );
            reader.sql("BEGIN READ ONLY", &[]).unwrap();
            let error = reader.sql("INSERT INTO t VALUES (30)", &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("25006"));
            reader.sql("ROLLBACK", &[]).unwrap();
        }
    }
}

#[test]
fn read_only_analysis_preserves_write_admission_after_nested_transaction_completion() {
    for provider in 0..3 {
        for commit_child in [false, true] {
            let (_directory, writer, reader) = sessions(provider);
            writer.sql("INSERT INTO t VALUES (20)", &[]).unwrap();
            reader.sql("BEGIN READ ONLY", &[]).unwrap();
            reader.begin().unwrap();
            reader.run_analyze(Some("t")).unwrap();
            if commit_child {
                reader.commit().unwrap();
            } else {
                reader.rollback().unwrap();
            }
            assert!(reader.current_transaction_is_read_only());
            reader.commit().unwrap();
            assert_eq!(persisted_rows(&writer), if commit_child { 2 } else { 1 });
        }
    }
}

#[test]
fn analysis_and_a_later_row_write_preserve_both_commits_and_pending_maintenance() {
    for provider in 0..3 {
        let (_directory, writer, analyst) = sessions(provider);
        analyst.sql("BEGIN; ANALYZE t", &[]).unwrap();
        // Fix the publication order: this INSERT commits after collection while ANALYZE still owns private catalog changes.
        writer.sql("INSERT INTO t VALUES (20)", &[]).unwrap();
        analyst.sql("COMMIT", &[]).unwrap();
        assert_eq!(persisted_rows(&writer), 1);
        assert!(crate::statistics::MaintenanceState::load(
            writer.storage.catalog.as_deref().unwrap(),
            "public.t"
        )
        .unwrap()
        .invalidates_existing_statistics());
        assert_eq!(writer.column_stats("t").unwrap()["v"].row_count, 2);
    }
}

#[test]
fn nested_analysis_resets_parent_maintenance_only_when_the_child_commits() {
    for provider in 0..3 {
        for commit_child in [false, true] {
            let (_directory, writer, reader) = sessions(provider);
            writer.begin().unwrap();
            writer.sql("INSERT INTO t VALUES (20)", &[]).unwrap();
            writer.begin().unwrap();
            writer.run_analyze(Some("t")).unwrap();
            if commit_child {
                writer.commit().unwrap();
            } else {
                writer.rollback().unwrap();
            }
            writer.commit().unwrap();
            let state = crate::statistics::MaintenanceState::load(
                reader.storage.catalog.as_deref().unwrap(),
                "public.t",
            )
            .unwrap();
            assert_eq!(state.dirty(), !commit_child);
            assert_eq!(persisted_rows(&reader), if commit_child { 2 } else { 1 });
            assert_eq!(reader.column_stats("t").unwrap()["v"].row_count, 2);
        }
    }
}

#[test]
fn legacy_plain_array_statistics_expose_partition_roots_as_inherited_and_standalone_as_local() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy-partition-stats.db");
    {
        let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
        engine
            .sql(
                "CREATE TABLE part_root (id integer) PARTITION BY RANGE (id);
                 CREATE TABLE part_leaf PARTITION OF part_root FOR VALUES FROM (0) TO (100);
                 INSERT INTO part_root VALUES (1), (2), (3);
                 CREATE TABLE leaf_tbl (id integer);
                 INSERT INTO leaf_tbl VALUES (1), (2), (3);
                 ANALYZE part_root;
                 ANALYZE leaf_tbl;",
                &[],
            )
            .unwrap();
        let catalog = engine.storage.catalog.as_deref().unwrap();
        for table in ["public.part_root", "public.leaf_tbl"] {
            let legacy = uqa_storage::ColumnStatsInput {
                table_name: table,
                column_name: "id",
                distinct_count: 3,
                null_count: 0,
                min_value: Some("1"),
                max_value: Some("3"),
                row_count: 3,
                histogram_json: "[1,2,3]",
                mcv_values_json: "[]",
                mcv_frequencies_json: "[]",
            };
            catalog.replace_column_stats(table, &[legacy]).unwrap();
            catalog
                .delete_metadata(
                    &uqa_planner::stored_column_statistics::extensions_metadata_key(table),
                )
                .unwrap();
        }
        engine.close().unwrap();
    }
    let reopened = crate::tests::providers::Provider::SQLiteNative.open(&path);
    let rows = reopened
        .sql(
            "SELECT tablename, inherited, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename IN ('part_root', 'leaf_tbl') AND attname = 'id'
             ORDER BY tablename, inherited",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["tablename"], Value::Str("leaf_tbl".into()));
    assert_eq!(rows[0]["inherited"], Value::Bool(false));
    assert_eq!(rows[1]["tablename"], Value::Str("part_root".into()));
    assert_eq!(rows[1]["inherited"], Value::Bool(true));
    reopened.close().unwrap();
}

#[test]
fn automatic_analyze_preserves_prior_local_statistics_after_parent_rows_are_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auto-inh-delete.db");
    let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
    engine.drive_statistics_manually();
    engine
        .sql(
            "CREATE TABLE inh_auto_p (id integer);
             CREATE TABLE inh_auto_c () INHERITS (inh_auto_p);
             INSERT INTO inh_auto_p VALUES (1), (2);
             INSERT INTO inh_auto_c VALUES (10), (20);
             ANALYZE inh_auto_p;
             DELETE FROM ONLY inh_auto_p;",
            &[],
        )
        .unwrap();
    // Force the maintenance record due and run the automatic collector directly.
    let catalog = engine.storage.catalog.as_deref().unwrap();
    let table = engine.try_table("public.inh_auto_p").unwrap().unwrap();
    let mut state = crate::statistics::MaintenanceState::load_for(
        catalog,
        "public.inh_auto_p",
        table.object_id(),
    )
    .unwrap();
    state
        .record_changes(table.object_id(), 1_000, None, crate::statistics::now_ms())
        .unwrap();
    state.save(catalog, "public.inh_auto_p").unwrap();
    assert!(engine.run_automatic_analyze("public.inh_auto_p").unwrap());

    let rows = engine
        .sql(
            "SELECT inherited, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'inh_auto_p' AND attname = 'id'
             ORDER BY inherited",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["inherited"], Value::Bool(false));
    assert_eq!(rows[0]["hist"], Value::Str("{1,2}".into()));
    assert_eq!(rows[1]["inherited"], Value::Bool(true));
    assert_eq!(rows[1]["hist"], Value::Str("{10,20}".into()));
    engine.close().unwrap();
}

#[test]
fn legacy_plain_array_statistics_preserve_unknown_provenance_on_ordinary_parent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy-ordinary-parent.db");
    {
        let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
        engine.drive_statistics_manually();
        engine
            .sql(
                "CREATE TABLE leg_p (id integer);
                 CREATE TABLE leg_c () INHERITS (leg_p);
                 INSERT INTO leg_p VALUES (1), (2);
                 INSERT INTO leg_c VALUES (10), (20);
                 ANALYZE leg_p;",
                &[],
            )
            .unwrap();
        let catalog = engine.storage.catalog.as_deref().unwrap();
        let legacy = uqa_storage::ColumnStatsInput {
            table_name: "public.leg_p",
            column_name: "id",
            distinct_count: 4,
            null_count: 0,
            min_value: Some("1"),
            max_value: Some("20"),
            row_count: 4,
            histogram_json: "[1,2,10,20]",
            mcv_values_json: "[]",
            mcv_frequencies_json: "[]",
        };
        catalog
            .replace_column_stats("public.leg_p", &[legacy])
            .unwrap();
        catalog
            .delete_metadata(
                &uqa_planner::stored_column_statistics::extensions_metadata_key("public.leg_p"),
            )
            .unwrap();
        engine.close().unwrap();
    }
    let reopened = crate::tests::providers::Provider::SQLiteNative.open(&path);
    reopened.drive_statistics_manually();
    // Legacy plain-array stats on an ordinary parent with children have unknown provenance and
    // must not be exposed as local (inherited = false) before refresh.
    let before = reopened
        .sql(
            "SELECT inherited, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'leg_p' AND attname = 'id'",
            &[],
        )
        .unwrap()
        .rows;
    assert!(
        before.is_empty(),
        "unknown-provenance legacy parent stats must not be mislabeled: {before:?}"
    );

    // Emptying only the parent and re-analyzing must not promote the legacy mixed distribution
    // into local_stats (inherited = false).
    reopened
        .sql("DELETE FROM ONLY leg_p; ANALYZE leg_p;", &[])
        .unwrap();
    let after = reopened
        .sql(
            "SELECT inherited, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'leg_p' AND attname = 'id'
             ORDER BY inherited",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(after.len(), 1, "expected only inherited row: {after:?}");
    assert_eq!(after[0]["inherited"], uqa_core::Value::Bool(true));
    assert_eq!(after[0]["hist"], uqa_core::Value::Str("{10,20}".into()));
    reopened.close().unwrap();
}

#[test]
fn empty_hierarchy_analyze_preserves_prior_distributions_and_records_zero_rows() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("empty-hierarchy-preserve.db");
    {
        let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
        engine.drive_statistics_manually();
        engine
            .sql(
                "CREATE TABLE emp_p (id integer);
                 CREATE TABLE emp_c () INHERITS (emp_p);
                 INSERT INTO emp_p VALUES (1), (2);
                 INSERT INTO emp_c VALUES (10), (20), (30);
                 ANALYZE emp_p;
                 DELETE FROM ONLY emp_p;
                 DELETE FROM emp_c;
                 ANALYZE emp_p;",
                &[],
            )
            .unwrap();
        assert_eq!(engine.column_stats("emp_p").unwrap()["id"].row_count, 0);
        let check_pg_stats = |eng: &Engine| {
            let rows = eng
                .sql(
                    "SELECT inherited, histogram_bounds::text AS hist
                     FROM pg_catalog.pg_stats
                     WHERE tablename = 'emp_p' AND attname = 'id'
                     ORDER BY inherited",
                    &[],
                )
                .unwrap()
                .rows;
            assert_eq!(
                rows.len(),
                2,
                "expected both local and inherited rows: {rows:?}"
            );
            assert_eq!(rows[0]["inherited"], uqa_core::Value::Bool(false));
            assert_eq!(rows[0]["hist"], uqa_core::Value::Str("{1,2}".into()));
            assert_eq!(rows[1]["inherited"], uqa_core::Value::Bool(true));
            assert_eq!(
                rows[1]["hist"],
                uqa_core::Value::Str("{1,2,10,20,30}".into())
            );
        };
        check_pg_stats(&engine);

        // Repeating explicit ANALYZE while still empty keeps both distributions intact.
        engine.sql("ANALYZE emp_p;", &[]).unwrap();
        assert_eq!(engine.column_stats("emp_p").unwrap()["id"].row_count, 0);
        check_pg_stats(&engine);

        // Automatic ANALYZE on the empty hierarchy also preserves both distributions and records 0 rows.
        let catalog = engine.storage.catalog.as_deref().unwrap();
        let table = engine.try_table("public.emp_p").unwrap().unwrap();
        let mut state = crate::statistics::MaintenanceState::load_for(
            catalog,
            "public.emp_p",
            table.object_id(),
        )
        .unwrap();
        state
            .record_changes(table.object_id(), 1_000, None, crate::statistics::now_ms())
            .unwrap();
        state.save(catalog, "public.emp_p").unwrap();
        assert!(engine.run_automatic_analyze("public.emp_p").unwrap());
        assert_eq!(engine.column_stats("emp_p").unwrap()["id"].row_count, 0);
        check_pg_stats(&engine);
        engine.close().unwrap();
    }

    let reopened = crate::tests::providers::Provider::SQLiteNative.open(&path);
    assert_eq!(reopened.column_stats("emp_p").unwrap()["id"].row_count, 0);
    let rows = reopened
        .sql(
            "SELECT inherited, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'emp_p' AND attname = 'id'
             ORDER BY inherited",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["inherited"], uqa_core::Value::Bool(false));
    assert_eq!(rows[0]["hist"], uqa_core::Value::Str("{1,2}".into()));
    assert_eq!(rows[1]["inherited"], uqa_core::Value::Bool(true));
    assert_eq!(
        rows[1]["hist"],
        uqa_core::Value::Str("{1,2,10,20,30}".into())
    );
    reopened.close().unwrap();
}

#[test]
fn automatic_analyze_preserves_explicit_statistics_for_skipped_column_types() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auto-preserve-skipped-cols.db");
    {
        let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
        engine.drive_statistics_manually();
        engine
            .sql(
                "CREATE TABLE auto_skip (id integer, tags integer[], meta jsonb);
                 INSERT INTO auto_skip VALUES
                     (1, ARRAY[1, 2], '{\"a\":1}'::jsonb),
                     (2, ARRAY[3], '{\"b\":2}'::jsonb),
                     (3, ARRAY[4, 5], '{\"c\":3}'::jsonb);
                 ANALYZE auto_skip;
                 INSERT INTO auto_skip VALUES (4, ARRAY[6], '{\"d\":4}'::jsonb);",
                &[],
            )
            .unwrap();
        let catalog = engine.storage.catalog.as_deref().unwrap();
        let table = engine.try_table("public.auto_skip").unwrap().unwrap();
        let mut state = crate::statistics::MaintenanceState::load_for(
            catalog,
            "public.auto_skip",
            table.object_id(),
        )
        .unwrap();
        state
            .record_changes(table.object_id(), 1_000, None, crate::statistics::now_ms())
            .unwrap();
        state.save(catalog, "public.auto_skip").unwrap();
        assert!(engine.run_automatic_analyze("public.auto_skip").unwrap());

        let rows = engine
            .sql(
                "SELECT attname, histogram_bounds::text AS hist
                 FROM pg_catalog.pg_stats
                 WHERE tablename = 'auto_skip'
                 ORDER BY attname",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(rows.len(), 3, "expected id, meta, and tags: {rows:?}");
        assert_eq!(rows[0]["attname"], uqa_core::Value::Str("id".into()));
        assert_eq!(rows[0]["hist"], uqa_core::Value::Str("{1,2,3,4}".into()));
        assert_eq!(rows[1]["attname"], uqa_core::Value::Str("meta".into()));
        assert_eq!(rows[2]["attname"], uqa_core::Value::Str("tags".into()));
        engine.close().unwrap();
    }

    let reopened = crate::tests::providers::Provider::SQLiteNative.open(&path);
    let rows = reopened
        .sql(
            "SELECT attname, histogram_bounds::text AS hist
             FROM pg_catalog.pg_stats
             WHERE tablename = 'auto_skip'
             ORDER BY attname",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(
        rows.len(),
        3,
        "persisted stats must retain skipped columns: {rows:?}"
    );
    assert_eq!(rows[0]["attname"], uqa_core::Value::Str("id".into()));
    assert_eq!(rows[0]["hist"], uqa_core::Value::Str("{1,2,3,4}".into()));
    assert_eq!(rows[1]["attname"], uqa_core::Value::Str("meta".into()));
    assert_eq!(rows[2]["attname"], uqa_core::Value::Str("tags".into()));
    reopened.close().unwrap();
}

#[test]
fn sampled_automatic_analyze_publishes_pg18_stadistinct_in_pg_stats() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auto-pg-stadistinct.db");
    let engine = crate::tests::providers::Provider::SQLiteNative.open(&path);
    engine.drive_statistics_manually();
    engine
        .sql(
            "CREATE TABLE auto_ndv (v integer, reversed integer);
             INSERT INTO auto_ndv SELECT g % 600,-g FROM generate_series(1, 8000) AS g;",
            &[],
        )
        .unwrap();
    assert!(engine.run_automatic_analyze("public.auto_ndv").unwrap());
    let stats = engine.column_stats("auto_ndv").unwrap();
    assert_eq!(stats["reversed"].correlation, Some(-1.0));
    let expected = stats["v"]
        .pg_stadistinct
        .expect("sampled automatic ANALYZE must retain pg_stadistinct");
    assert!(
        expected > 0.0 && expected < 800.0,
        "Haas-Stokes estimate for 600 distinct values in 8000 rows should stay near 600, got {expected}"
    );
    let rows = engine
        .sql(
            "SELECT n_distinct FROM pg_catalog.pg_stats WHERE tablename = 'auto_ndv' AND attname = 'v'",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["n_distinct"],
        uqa_core::Value::Float(f64::from(expected))
    );
    engine.close().unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(crate::tests::providers::Provider::SQLiteNative)]
#[case::sqlite_kv(crate::tests::providers::Provider::SQLiteKeyValue)]
#[case::redb(crate::tests::providers::Provider::Redb)]
fn automatic_partial_index_statistics_use_only_matching_sample_rows(
    #[case] provider: crate::tests::providers::Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("sampled-index"));
    engine.drive_statistics_manually();
    engine
        .sql(
            "CREATE TABLE sampled(id integer, active boolean);
        CREATE INDEX sampled_expr ON sampled ((id*2)) WHERE active;
        INSERT INTO sampled VALUES (1,true),(2,false),(3,true),(4,true);
        ANALYZE sampled; UPDATE sampled SET active=false WHERE id=3;
        INSERT INTO sampled VALUES (5,true)",
            &[],
        )
        .unwrap();
    let name = "public.sampled";
    let catalog = engine.storage.catalog.as_deref().unwrap();
    let table = engine.try_table(name).unwrap().unwrap();
    let mut maintenance =
        crate::statistics::MaintenanceState::load_for(catalog, name, table.object_id()).unwrap();
    maintenance
        .record_changes(table.object_id(), 1_000, None, crate::statistics::now_ms())
        .unwrap();
    maintenance.save(catalog, name).unwrap();
    assert!(engine.run_automatic_analyze(name).unwrap());
    let stats = engine
        .sql(
            "SELECT histogram_bounds::text AS h FROM pg_stats WHERE tablename='sampled_expr'",
            &[],
        )
        .unwrap();
    assert_eq!(stats.rows[0]["h"], uqa_core::Value::Str("{2,8,10}".into()));
    let class = engine
        .sql(
            "SELECT reltuples::bigint AS n FROM pg_class WHERE oid='sampled_expr'::regclass",
            &[],
        )
        .unwrap();
    assert_eq!(class.rows[0]["n"], uqa_core::Value::Int(3));
}

#[test]
fn column_statistics_targets_apply_to_inheritors_and_respect_only() {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::tests::providers::Provider::Memory.open(directory.path());
    db.sql(
        "CREATE TABLE parent(a int, b text DEFAULT 'p');
            CREATE TABLE child(c int) INHERITS(parent)",
        &[],
    )
    .unwrap();
    let default_identity = || {
        db.sql(
            "SELECT oid::bigint AS identity FROM pg_catalog.pg_attrdef WHERE adrelid='parent'::regclass ORDER BY oid",
            &[],
        )
        .unwrap()
        .rows
        .remove(0)["identity"]
            .clone()
    };
    let targets = || {
        db.sql(
            "SELECT attrelid::regclass::text AS relation, attstattarget
        FROM pg_catalog.pg_attribute WHERE attrelid IN ('parent'::regclass,'child'::regclass)
        AND attname='b' ORDER BY 1",
            &[],
        )
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row["attstattarget"].clone())
        .collect::<Vec<_>>()
    };
    db.sql("ALTER TABLE child ALTER COLUMN b SET STATISTICS 7", &[])
        .unwrap();
    assert_eq!(targets(), [Value::Int(7), Value::Null]);
    let previous = default_identity();
    db.sql(
        "ALTER TABLE parent ALTER COLUMN b SET STATISTICS 2;
            ALTER TABLE ONLY parent ALTER COLUMN b SET STATISTICS 0",
        &[],
    )
    .unwrap();
    assert_eq!(targets(), [Value::Int(2), Value::Int(0)]);
    assert_eq!(default_identity(), previous);
    db.sql(
        "ALTER TABLE parent ALTER COLUMN b SET STATISTICS 10001",
        &[],
    )
    .unwrap();
    let maximum = i64::from(uqa_sql::schema::statistics::MAX_TARGET);
    assert_eq!(targets(), [Value::Int(maximum), Value::Int(maximum)]);
    for (sql, state) in [
        (
            "ALTER TABLE parent ALTER COLUMN bogus SET STATISTICS 4",
            "42703",
        ),
        (
            "ALTER TABLE parent ALTER COLUMN xmin SET STATISTICS 4",
            "0A000",
        ),
        (
            "ALTER TABLE parent ALTER COLUMN b SET STATISTICS -2",
            "22023",
        ),
    ] {
        let err = db.sql(sql, &[]).unwrap_err();
        assert_eq!(err.sqlstate(), Some(state), "{sql}");
    }
    db.sql(
        "ALTER TABLE parent ALTER COLUMN b SET STATISTICS DEFAULT",
        &[],
    )
    .unwrap();
    assert_eq!(targets(), [Value::Null, Value::Null]);
}

#[test]
fn disabled_columns_keep_prior_distributions_during_automatic_analysis() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("targets.db");
    let db = crate::tests::providers::Provider::SQLiteNative.open(&path);
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE sizes(a integer,b integer,raw text);
            ALTER TABLE sizes ALTER COLUMN a SET STATISTICS 2, ALTER COLUMN raw SET STATISTICS 0;
            INSERT INTO sizes SELECT i,i,repeat('x',32000) FROM generate_series(1,75) AS s(i);
            ANALYZE sizes",
        &[],
    )
    .unwrap();
    let original = db.column_stats("sizes").unwrap();
    db.sql(
        "ALTER TABLE sizes ALTER COLUMN a SET STATISTICS 0, ALTER COLUMN b SET STATISTICS 3;
         UPDATE sizes SET a=a+100,b=b+100",
        &[],
    )
    .unwrap();
    assert_eq!(original["a"].histogram.len(), 3);
    assert!(!original.contains_key("raw"));
    assert!(db.run_automatic_analyze("public.sizes").unwrap());
    let fresh = db.column_stats("sizes").unwrap();
    assert_eq!(fresh["a"].histogram, original["a"].histogram);
    assert_eq!(fresh["b"].histogram.len(), 4);
    assert!(!fresh.contains_key("raw"));
}

#[test]
fn analyze_reloptions_reject_invalid_changes_atomically() {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::tests::providers::Provider::Memory.open(directory.path());
    db.sql(
        "CREATE TABLE events(id integer) WITH (autovacuum_enabled=false);
            CREATE TABLE split_events(id integer) PARTITION BY RANGE(id)",
        &[],
    )
    .unwrap();
    for (sql,expected) in [
       ("ALTER TABLE events SET (autovacuum_enabled=true, autovacuum_analyze_threshold=-1)","22023"),
       ("ALTER TABLE events SET (autovacuum_analyze_threshold=2147483648)","22023"),
       ("ALTER TABLE events SET (autovacuum_enabled='bogus')","22023"),
       ("ALTER TABLE events SET (autovacuum_analyze_scale_factor=100.1)","22023"),
       ("ALTER TABLE events SET (autovacuum_analyze_threshold=1,autovacuum_analyze_threshold=2)","22023"),
       ("ALTER TABLE events RESET(autovacuum_enabled=false)","42601"),
       ("ALTER TABLE split_events SET(autovacuum_enabled=false)","42809"),
    ]{
        let err=db.sql(sql,&[]).unwrap_err();
        assert_eq!(err.sqlstate(),Some(expected),"{sql}");
    }
    let opts = || {
        db.sql(
            "SELECT reloptions::text AS opts FROM pg_class WHERE oid='events'::regclass",
            &[],
        )
        .unwrap()
        .rows[0]["opts"]
            .clone()
    };
    assert_eq!(opts(), Value::Str("{autovacuum_enabled=false}".into()));
    db.sql("ALTER TABLE events RESET(unavailable); ALTER TABLE events RESET(autovacuum_enabled,autovacuum_enabled)",&[]).unwrap();
    assert_eq!(opts(), Value::Null);
}

#[test]
fn analyze_uses_the_session_target_except_on_overridden_columns() {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::tests::providers::Provider::Memory.open(directory.path());
    for sql in [
        "SET autovacuum=off",
        "RESET autovacuum",
        "SET autovacuum_analyze_threshold=1",
        "SET autovacuum_analyze_scale_factor=0.25",
    ] {
        let error = db.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("55P02"), "{sql}");
    }
    for sql in [
        "SET default_statistics_target=0",
        "SET default_statistics_target=10001",
    ] {
        let error = db.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("22023"), "{sql}");
    }
    db.sql(
        "SET default_statistics_target=3;
            CREATE TABLE sample(key integer,other integer);
            ALTER TABLE sample ALTER COLUMN key SET STATISTICS 7;
            INSERT INTO sample SELECT i,i FROM generate_series(1,100) g(i);
            ANALYZE sample",
        &[],
    )
    .unwrap();
    let distribution = || {
        let stats = db.column_stats("sample").unwrap();
        [stats["key"].histogram.len(), stats["other"].histogram.len()]
    };
    assert_eq!(distribution(), [8, 4]);
    db.sql(
        "BEGIN; SET LOCAL default_statistics_target=5; ANALYZE sample",
        &[],
    )
    .unwrap();
    assert_eq!(distribution(), [8, 6]);
    db.sql("COMMIT; ANALYZE sample", &[]).unwrap();
    assert_eq!(distribution(), [8, 4]);
    db.sql("RESET default_statistics_target;ANALYZE sample", &[])
        .unwrap();
    assert_eq!(distribution(), [8, 100]);
}
