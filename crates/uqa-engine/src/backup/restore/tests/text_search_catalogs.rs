//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn overlapping_dictionary_deletion_preserves_the_recorded_mapping_oid(#[case] provider: Provider) {
    let ((before, old_deps), (after, new_deps)) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE TEXT SEARCH CONFIGURATION dependency_target (PARSER=pg_catalog.default)", &[]).unwrap();
        },
        |engine| {
            let writer = engine.new_session().unwrap();
            let dropper = engine.new_session().unwrap();
            writer.sql(
                "BEGIN;
                 CREATE TEXT SEARCH CONFIGURATION dependency_copy (COPY=pg_catalog.english);
                 ALTER TEXT SEARCH CONFIGURATION dependency_target ADD MAPPING FOR word WITH pg_catalog.english_stem",
                &[],
            ).unwrap();
            dropper
                .sql(
                    "BEGIN; SET LOCAL lock_timeout='2s';
                 DROP TEXT SEARCH DICTIONARY pg_catalog.english_stem CASCADE; COMMIT",
                    &[],
                )
                .unwrap();
            writer.sql("COMMIT", &[]).unwrap();
        },
        |engine| {
            let mappings = engine.sql(
                "SELECT c.cfgname, m.mapdict, (d.oid IS NULL) AS missing
                 FROM pg_ts_config c JOIN pg_ts_config_map m ON m.mapcfg=c.oid
                 LEFT JOIN pg_ts_dict d ON d.oid=m.mapdict
                 WHERE c.cfgname IN ('dependency_target','dependency_copy') AND m.maptokentype=2 ORDER BY c.cfgname",
                &[],
            ).unwrap();
            let dependencies = engine.sql(
                "SELECT count(*) AS n FROM pg_depend WHERE classid=3602 AND refclassid=3600 AND refobjid=13247",
                &[],
            ).unwrap();
            (mappings.rows, dependencies.rows[0]["n"].clone())
        },
    );
    assert!(before.is_empty());
    assert_eq!(old_deps, Value::Int(3));
    assert_eq!(after.len(), 2);
    assert_eq!(after[0]["cfgname"], Value::Str("dependency_copy".into()));
    assert_eq!(after[1]["cfgname"], Value::Str("dependency_target".into()));
    for row in after {
        assert_eq!(row["mapdict"], Value::Int(13_247));
        assert_eq!(row["missing"], Value::Bool(true));
    }
    assert_eq!(new_deps, Value::Int(2));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn dictionary_cascade_restores_dependent_and_surviving_configurations(#[case] provider: Provider) {
    let ((before, old_counts), (after, new_counts)) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE SCHEMA ts_archive;
                 CREATE TEXT SEARCH CONFIGURATION ts_archive.keep (COPY=pg_catalog.simple);
                 CREATE TEXT SEARCH CONFIGURATION ts_archive.dependent (COPY=pg_catalog.english);
                 CREATE TEXT SEARCH CONFIGURATION ts_archive.changed (COPY=pg_catalog.english)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql(
                "ALTER TEXT SEARCH CONFIGURATION ts_archive.changed ALTER MAPPING REPLACE english_stem WITH simple;
                 DROP TEXT SEARCH DICTIONARY pg_catalog.english_stem CASCADE;
                 CREATE TEXT SEARCH CONFIGURATION ts_archive.added (COPY=ts_archive.keep)",
                &[],
            ).unwrap();
        },
        |engine| {
            let configs = engine
                .sql(
                    "SELECT c.cfgname,c.oid,m.mapseqno,d.dictname,d.oid AS dict_oid
                 FROM pg_ts_config c JOIN pg_namespace n ON n.oid=c.cfgnamespace
                 JOIN pg_ts_config_map m ON m.mapcfg=c.oid JOIN pg_ts_dict d ON d.oid=m.mapdict
                 WHERE n.nspname='ts_archive' AND m.maptokentype=2 ORDER BY c.cfgname,m.mapseqno",
                    &[],
                )
                .unwrap();
            let counts = engine.sql(
                "SELECT (SELECT count(*) FROM pg_ts_dict WHERE dictname='english_stem') AS dictionary,
                        (SELECT count(*) FROM pg_depend WHERE classid=3602 AND refclassid=3600 AND refobjid=13247) AS dependencies",
                &[],
            ).unwrap();
            (configs.rows, counts.rows)
        },
    );
    assert_eq!(old_counts[0]["dictionary"], Value::Int(1));
    assert_eq!(old_counts[0]["dependencies"], Value::Int(5));
    assert_eq!(new_counts[0]["dictionary"], Value::Int(0));
    assert_eq!(new_counts[0]["dependencies"], Value::Int(0));
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[1]["cfgname"], Value::Str("dependent".into()));
    assert_eq!(after[0]["cfgname"], Value::Str("added".into()));
    assert_eq!(before[0]["cfgname"], Value::Str("changed".into()));
    assert_eq!(after[1]["cfgname"], before[0]["cfgname"]);
    assert_eq!(after[1]["oid"], before[0]["oid"]);
    assert_eq!(before[0]["dictname"], Value::Str("english_stem".into()));
    assert_eq!(after[1]["dictname"], Value::Str("simple".into()));
    assert_eq!(before[2]["cfgname"], Value::Str("keep".into()));
    assert_eq!(before[2], after[2]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn text_search_configuration_changes_retain_dictionary_order_and_oids(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE SCHEMA ts_archive;
                     CREATE TEXT SEARCH CONFIGURATION ts_archive.saved (PARSER=pg_catalog.default);
                     ALTER TEXT SEARCH CONFIGURATION ts_archive.saved ADD MAPPING FOR word WITH simple, english_stem, simple;
                     CREATE TEXT SEARCH CONFIGURATION ts_archive.retired (COPY=ts_archive.saved)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "CREATE TEXT SEARCH CONFIGURATION ts_archive.added (COPY=ts_archive.saved);
                     ALTER TEXT SEARCH CONFIGURATION ts_archive.saved ALTER MAPPING FOR word WITH russian_stem, simple;
                     DROP TEXT SEARCH CONFIGURATION ts_archive.retired, pg_catalog.english;
                     ALTER TEXT SEARCH CONFIGURATION pg_catalog.simple ALTER MAPPING FOR word WITH english_stem;
                     ALTER SCHEMA ts_archive RENAME TO ts_renamed",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let query = "SELECT c.oid,c.cfgname,n.nspname,c.cfgowner,c.cfgparser,m.mapseqno,d.dictname
                FROM pg_ts_config c JOIN pg_namespace n ON c.cfgnamespace=n.oid
                JOIN pg_ts_config_map m ON c.oid=m.mapcfg JOIN pg_ts_dict d ON m.mapdict=d.oid
                WHERE (n.nspname IN ('ts_archive','ts_renamed') OR (n.nspname='pg_catalog' AND c.cfgname IN ('english','simple'))) AND m.maptokentype=2
                ORDER BY n.nspname,c.cfgname,m.mapseqno";
            let mut bytes = Vec::new();
            engine
                .copy_to(&format!("COPY ({query}) TO STDOUT"), &mut bytes)
                .unwrap();
            String::from_utf8(bytes).unwrap()
        },
    );
    assert!(initial.contains("\tretired\t"));
    assert!(initial.contains("\tenglish\tpg_catalog\t"));
    assert!(changed.contains("\tadded\tts_renamed\t"));
    assert!(!changed.contains("\tts_archive\t"));
    let original = initial
        .lines()
        .find(|row| row.contains("\tsaved\tts_archive\t"))
        .unwrap()
        .split('\t')
        .collect::<Vec<_>>();
    let renamed = changed
        .lines()
        .find(|row| row.contains("\tsaved\tts_renamed\t"))
        .unwrap()
        .split('\t')
        .collect::<Vec<_>>();
    assert_eq!(original[0], renamed[0]);
    assert_eq!(&original[3..5], &renamed[3..5]);
    assert!(!changed.contains("\tretired\t"));
    assert!(!changed.contains("\tenglish\tpg_catalog\t"));
    assert!(changed
        .lines()
        .any(|line| line.contains("\tsaved\t") && line.ends_with("\t1\trussian_stem")));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn text_search_views_and_catalog_grants_follow_the_restored_snapshot(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE ts_reader;
                 REVOKE SELECT ON pg_catalog.pg_ts_dict, pg_catalog.pg_ts_config_map FROM PUBLIC;
                 GRANT SELECT ON pg_catalog.pg_ts_dict TO ts_reader;
                 CREATE VIEW saved_ts_mapping AS
                 SELECT d.dictname FROM pg_catalog.pg_ts_config c
                 JOIN pg_catalog.pg_ts_config_map m ON m.mapcfg=c.oid
                 JOIN pg_catalog.pg_ts_dict d ON d.oid=m.mapdict
                 WHERE c.cfgname='russian' AND m.maptokentype=1",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "REVOKE SELECT ON pg_catalog.pg_ts_dict FROM ts_reader;
                 GRANT SELECT ON pg_catalog.pg_ts_config_map TO ts_reader;
                 CREATE OR REPLACE VIEW saved_ts_mapping AS
                 SELECT d.dictname FROM pg_catalog.pg_ts_config c
                 JOIN pg_catalog.pg_ts_config_map m ON m.mapcfg=c.oid
                 JOIN pg_catalog.pg_ts_dict d ON d.oid=m.mapdict
                 WHERE c.cfgname='russian' AND m.maptokentype=2",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let result=engine.sql(
                "SELECT dictname,
                 has_table_privilege('ts_reader','pg_catalog.pg_ts_dict','SELECT') AS dict_access,
                 has_table_privilege('ts_reader','pg_catalog.pg_ts_config_map','SELECT') AS map_access
                 FROM saved_ts_mapping",
                &[],
            ).unwrap();
            assert_eq!(result.rows.len(), 1);
            [
                result.rows[0]["dictname"].clone(),
                result.rows[0]["dict_access"].clone(),
                result.rows[0]["map_access"].clone(),
            ]
        },
    );
    assert_eq!(
        initial,
        [
            Value::Str("english_stem".into()),
            Value::Bool(true),
            Value::Bool(false)
        ]
    );
    assert_eq!(
        changed,
        [
            Value::Str("russian_stem".into()),
            Value::Bool(false),
            Value::Bool(true)
        ]
    );
}
