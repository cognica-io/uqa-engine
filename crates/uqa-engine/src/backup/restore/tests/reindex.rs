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
fn restore_rebuilt_index_storage_and_identity(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE tracked(k int PRIMARY KEY, v int);
                    INSERT INTO tracked VALUES(1,4),(2,7),(3,10);
                    CREATE UNIQUE INDEX tracked_value ON tracked((v*2));
                    ALTER TABLE tracked CLUSTER ON tracked_value;
                    CREATE INDEX retired ON tracked(v)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX retired;
                    UPDATE tracked SET v=6 WHERE k=1;
                    REINDEX INDEX tracked_value;
                    CREATE INDEX added ON tracked(v) WHERE v>5",
                &[],
            )
            .unwrap();
        },
        |db| {
            let row=db.sql("SELECT c.oid,c.relfilenode,i.indisclustered,i.indisvalid,i.indisready,i.indislive,
                    to_regclass('added') IS NOT NULL AS added, to_regclass('retired') IS NOT NULL AS retired,
                    (SELECT count(*) FROM tracked WHERE (v*2)=12) AS matches,
                    (SELECT relfilenode FROM pg_class WHERE oid='tracked_pkey'::regclass) AS sibling,
                    (SELECT count(*) FROM pg_stat_progress_create_index) AS active
                    FROM pg_class c JOIN pg_index i ON i.indexrelid=c.oid WHERE c.oid='tracked_value'::regclass",&[]).unwrap().rows.remove(0);
            db.sql("BEGIN", &[]).unwrap();
            let duplicate = db.sql("INSERT INTO tracked VALUES (4,7)", &[]).unwrap_err();
            assert_eq!(duplicate.sqlstate(), Some("23505"), "{duplicate}");
            db.sql("ROLLBACK", &[]).unwrap();
            row
        },
    );
    assert_eq!(initial["oid"], changed["oid"]);
    assert_eq!(initial["sibling"], changed["sibling"]);
    assert_ne!(initial["relfilenode"], changed["relfilenode"]);
    for (state, updated) in [(&initial, false), (&changed, true)] {
        for key in ["indisclustered", "indisvalid", "indisready", "indislive"] {
            assert_eq!(state[key], Value::Bool(true), "{key}");
        }
        assert_eq!(state["added"], Value::Bool(updated));
        assert_eq!(state["retired"], Value::Bool(!updated));
        assert_eq!(state["matches"], Value::Int(i64::from(updated)));
        assert_eq!(state["active"], Value::Int(0));
    }
}
