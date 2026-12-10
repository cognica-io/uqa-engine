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
fn restore_index_progress_views_and_index_replacement(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE progress_reader;
                    CREATE TABLE tracked(v integer);
                    INSERT INTO tracked VALUES (4),(8);
                    CREATE INDEX first_index ON tracked((v+1));
                    CREATE VIEW build_progress AS SELECT pid,phase,blocks_done FROM pg_catalog.pg_stat_progress_create_index;
                    GRANT SELECT ON build_progress TO progress_reader;
                    CREATE VIEW handler_phase AS SELECT pg_catalog.pg_indexam_progress_phasename(403::oid,3::bigint) AS phase", &[]).unwrap();
        },
        |db| {
            db.sql("REVOKE SELECT ON build_progress FROM progress_reader;
                    DROP INDEX first_index;
                    CREATE INDEX replacement_index ON tracked((v*2));
                    UPDATE tracked SET v=5 WHERE v=4;
                    CREATE OR REPLACE VIEW handler_phase AS SELECT pg_catalog.pg_indexam_progress_phasename(2742::oid,3::bigint) AS phase", &[]).unwrap();
        },
        |db| {
            let row = db
                .sql(
                    "SELECT (SELECT phase FROM handler_phase) AS phase,
                     has_table_privilege('progress_reader','build_progress','SELECT') AS granted,
                     (SELECT count(*) FROM build_progress) AS active,
                     to_regclass('first_index') IS NOT NULL AS first_index,
                     to_regclass('replacement_index') IS NOT NULL AS replacement,
                     (SELECT min(v) FROM tracked) AS smallest",
                    &[],
                )
                .unwrap()
                .rows
                .remove(0);
            [
                "phase",
                "granted",
                "active",
                "first_index",
                "replacement",
                "smallest",
            ]
            .map(|key| row[key].clone())
        },
    );
    assert_eq!(
        initial,
        [
            Value::Str("sorting live tuples".into()),
            Value::Bool(true),
            Value::Int(0),
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(4)
        ]
    );
    assert_eq!(
        changed,
        [
            Value::Str("sorting tuples (workers)".into()),
            Value::Bool(false),
            Value::Int(0),
            Value::Bool(false),
            Value::Bool(true),
            Value::Int(5)
        ]
    );
}
