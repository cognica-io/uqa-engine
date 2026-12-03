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
