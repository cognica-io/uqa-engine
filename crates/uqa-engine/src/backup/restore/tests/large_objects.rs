//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;

fn page_values(engine: &Engine) -> Vec<(Value, Value, Value)> {
    engine
        .sql(
            "SELECT loid, pageno, data FROM pg_catalog.pg_largeobject ORDER BY loid, pageno",
            &[],
        )
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            (
                row["loid"].clone(),
                row["pageno"].clone(),
                row["data"].clone(),
            )
        })
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn page_catalog_privileges_and_cursor_snapshot(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("source"));
    engine
        .sql("CREATE ROLE lo_owner; CREATE ROLE lo_reader; SET ROLE lo_owner; SELECT lo_from_bytea(73, decode('7f','hex')); RESET ROLE", &[])
        .unwrap();
    for role in ["lo_owner", "lo_reader"] {
        engine
            .sql(&format!("BEGIN; SET LOCAL ROLE {role}"), &[])
            .unwrap();
        let rows = engine
            .sql("SELECT oid FROM pg_largeobject_metadata WHERE oid=73", &[])
            .unwrap()
            .rows;
        assert_eq!(rows[0]["oid"], Value::Int(73));
        let error = engine
            .sql("SELECT data FROM pg_largeobject", &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("42501"), "{error}");
        engine.sql("ROLLBACK", &[]).unwrap();
    }
    engine.sql("GRANT SELECT ON pg_catalog.pg_largeobject TO lo_reader; BEGIN; SET LOCAL ROLE lo_reader", &[]).unwrap();
    assert_eq!(
        page_values(&engine),
        [(Value::Int(73), Value::Int(0), Value::Bytes(vec![0x7f]))]
    );
    engine.sql("ROLLBACK; BEGIN; DECLARE saved_pages NO SCROLL CURSOR FOR SELECT pageno,data FROM pg_largeobject WHERE loid=73 ORDER BY pageno", &[]).unwrap();
    engine
        .sql(
            "SELECT lo_put(73, 0, decode('80','hex')); SELECT lo_put(73, 4096, decode('ff','hex'))",
            &[],
        )
        .unwrap();
    assert_eq!(page_values(&engine).len(), 2);
    let retained = engine.sql("FETCH ALL FROM saved_pages", &[]).unwrap().rows;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0]["pageno"], Value::Int(0));
    assert_eq!(retained[0]["data"], Value::Bytes(vec![0x7f]));
    engine.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(
        page_values(&engine),
        [(Value::Int(73), Value::Int(0), Value::Bytes(vec![0x7f]))]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restore_large_object_catalogs(#[case] provider: Provider) {
    let ((before, initial_pages), (after, changed_pages)) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE lo_owner;
                 CREATE ROLE lo_reader;
                 SET ROLE lo_owner;
                 SELECT lo_from_bytea(1, decode('ff','hex'));
                 SELECT lo_from_bytea(2, decode('0080','hex'));
                 SELECT lo_put(2, 8193, decode('aa','hex'));
                 SELECT lo_create(3);
                 SELECT lo_put(3, 4096, decode('fc','hex'));
                 REVOKE ALL ON LARGE OBJECT 2 FROM lo_owner;
                 GRANT SELECT ON LARGE OBJECT 2 TO lo_reader;
                 RESET ROLE",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "BEGIN;
                 SELECT lo_unlink(1);
                 SELECT lo_truncate64(lo_open(2, 131072), 2048);
                 SELECT lo_put(2, 4099, decode('bb','hex'));
                 GRANT UPDATE ON LARGE OBJECT 2 TO lo_reader WITH GRANT OPTION;
                 SET LOCAL ROLE lo_owner;
                 SELECT lo_create(4);
                 REVOKE ALL ON LARGE OBJECT 4 FROM lo_owner;
                 COMMIT",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            assert_eq!(
                engine
                    .sql("SELECT lo_get(3, 4096, 1) AS data", &[])
                    .unwrap()
                    .rows[0]["data"],
                Value::Bytes(vec![0xfc])
            );
            let metadata = engine.sql(
            "SELECT oid, lomowner::regrole::text AS owner, lomacl::text AS acl, has_largeobject_privilege('lo_reader', oid, 'SELECT') AS can_read, has_largeobject_privilege('lo_reader', oid, 'UPDATE WITH GRANT OPTION') AS can_delegate_write FROM pg_catalog.pg_largeobject_metadata ORDER BY oid", &[],
        ).unwrap().rows;
            (metadata, page_values(engine))
        },
    );
    let page = |oid, number, bytes: &[u8]| {
        (
            Value::Int(oid),
            Value::Int(number),
            Value::Bytes(bytes.to_vec()),
        )
    };
    assert_eq!(
        initial_pages,
        [
            page(1, 0, &[0xff]),
            page(2, 0, &[0, 0x80]),
            page(2, 4, &[0, 0xaa]),
            page(3, 2, &[0xfc])
        ]
    );
    assert_eq!(
        changed_pages,
        [
            page(2, 0, &[0, 0x80]),
            page(2, 1, &[]),
            page(2, 2, &[0, 0, 0, 0xbb]),
            page(3, 2, &[0xfc])
        ]
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[0]["oid"], Value::Int(1));
    assert_eq!(before[0]["acl"], Value::Null);
    assert_eq!(
        before[1]["acl"],
        Value::Str("{lo_reader=r/lo_owner}".into())
    );
    assert_eq!(before[1]["can_read"], Value::Bool(true));
    assert_eq!(before[1]["can_delegate_write"], Value::Bool(false));
    assert_eq!(after[0]["can_read"], Value::Bool(true));
    assert_eq!(after[0]["can_delegate_write"], Value::Bool(true));
    assert_eq!(after[2]["can_read"], Value::Bool(false));
    assert_eq!(before[2], after[1]);
    assert_eq!(after[0]["oid"], Value::Int(2));
    assert_eq!(
        after[0]["acl"],
        Value::Str("{lo_reader=rw*/lo_owner}".into())
    );
    assert_eq!(after[2]["oid"], Value::Int(4));
    assert_eq!(after[2]["acl"], Value::Str("{}".into()));
    assert!(before
        .iter()
        .chain(&after)
        .all(|row| row["owner"] == Value::Str("lo_owner".into())));
}
