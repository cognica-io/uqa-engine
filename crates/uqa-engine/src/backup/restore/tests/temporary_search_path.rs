//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_live_and_restored, Observation};
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn lazy_namespace_is_session_local_across_full_and_incremental_restores(
    #[case] provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE TABLE lasting (id int PRIMARY KEY, note text);
                INSERT INTO lasting VALUES (1, 'keep'), (2, 'update'), (3, 'remove')",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "SET search_path=pg_temp,public; SELECT current_schema(); RESET search_path;
                UPDATE lasting SET note = 'changed' WHERE id=2;
                DELETE FROM lasting WHERE id=3;
                INSERT INTO lasting VALUES (4, 'added');
                CREATE TABLE after_fetch (id int)",
                &[],
            )
            .unwrap();
        },
        |db, origin| {
            let rows = db
                .sql("SELECT id, note FROM lasting ORDER BY id", &[])
                .unwrap()
                .rows;
            let oid = db
                .sql(
                    "SELECT oid FROM pg_class WHERE relname = 'after_fetch'",
                    &[],
                )
                .unwrap()
                .rows;
            let state = db
                .sql("SELECT pg_my_temp_schema() <> 0 AS allocated", &[])
                .unwrap();
            assert_eq!(
                state.rows[0]["allocated"],
                Value::Bool(origin == Observation::Live && !oid.is_empty())
            );
            (rows, oid)
        },
    );
    assert!(before.1.is_empty());
    assert_eq!(after.1.len(), 1);
    assert_eq!(before.0[0], after.0[0]);
    assert_eq!(after.0[1]["note"], Value::Str("changed".into()));
    assert_eq!(after.0[2]["id"], Value::Int(4));
}
