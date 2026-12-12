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
fn restore_clustering_preference_positions_and_progress_view(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE reader;
                    CREATE TABLE tracked(k integer PRIMARY KEY,v integer);
                    INSERT INTO tracked VALUES (2,20),(1,30),(3,10);
                    CREATE INDEX initial_key ON tracked(v);
                    CREATE VIEW progress AS SELECT pid,command,phase FROM pg_catalog.pg_stat_progress_cluster;
                    GRANT SELECT ON progress TO reader;
                    CLUSTER tracked USING initial_key", &[]).unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX initial_key;
                    DELETE FROM tracked WHERE k=2;
                    UPDATE tracked SET v=40 WHERE k=1;
                    INSERT INTO tracked VALUES (4,50);
                    CREATE INDEX replacement ON tracked(v DESC);
                    REVOKE SELECT ON progress FROM reader;
                    CLUSTER tracked USING replacement",
                &[],
            )
            .unwrap();
            db.sql("VACUUM FULL tracked", &[]).unwrap();
        },
        |db| {
            let data = db
                .sql(
                    "SELECT k,v,_doc_id AS id,ctid::text AS pos FROM tracked ORDER BY k",
                    &[],
                )
                .unwrap()
                .rows;
            let summary = db
                .sql(
                    "SELECT (SELECT count(*) FROM progress) AS active,
                        (SELECT reltuples::bigint FROM pg_class WHERE oid='tracked'::regclass) AS heap_rows,
                        (SELECT relpages FROM pg_class WHERE oid='tracked'::regclass) AS heap_pages,
                        (SELECT c.reltuples::bigint FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
                         WHERE i.indrelid='tracked'::regclass AND i.indisclustered) AS index_rows,
                        (SELECT c.relpages FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
                         WHERE i.indrelid='tracked'::regclass AND i.indisclustered) AS index_pages,
                        has_table_privilege('reader','progress','SELECT') AS granted,
                        to_regclass('initial_key') IS NOT NULL AS old_key,
                        to_regclass('replacement') IS NOT NULL AS new_key,
                        (SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
                         WHERE i.indrelid='tracked'::regclass AND i.indisclustered) AS preference",
                    &[],
                )
                .unwrap()
                .rows
                .remove(0);
            (data, summary)
        },
    );
    for ((rows, summary), preference, granted, positions) in [
        (
            initial,
            "initial_key",
            true,
            [(1, "(0,3)"), (2, "(0,2)"), (3, "(0,1)")],
        ),
        (
            changed,
            "replacement",
            false,
            [(1, "(0,2)"), (3, "(0,3)"), (4, "(0,1)")],
        ),
    ] {
        assert_eq!(summary["active"], Value::Int(0));
        assert_eq!(summary["heap_rows"], Value::Int(3));
        assert_eq!(summary["heap_pages"], Value::Int(1));
        assert_eq!(summary["index_rows"], Value::Int(3));
        assert_eq!(summary["index_pages"], Value::Int(2));
        assert_eq!(summary["granted"], Value::Bool(granted));
        assert_eq!(summary["old_key"], Value::Bool(granted));
        assert_eq!(summary["new_key"], Value::Bool(!granted));
        assert_eq!(summary["preference"], Value::Str(preference.into()));
        assert_eq!(rows.len(), positions.len());
        for (row, (key, position)) in rows.iter().zip(positions) {
            assert_eq!(row["k"], Value::Int(key));
            assert_eq!(row["pos"], Value::Str(position.into()));
        }
    }
}
