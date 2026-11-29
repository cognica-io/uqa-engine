//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Public COPY constraint enforcement across statements, readers, undo and durable reopen.

use super::providers::{native_with_retention, Provider};
use crate::Engine;
use std::fmt::Write as _;
use uqa_core::Value;
use uqa_storage::mvcc::VersionedSessionOptions;
use uqa_storage_sqlite::ManagedConnection;

fn count(engine: &Engine, predicate: &str) -> Value {
    engine
        .sql(
            &format!("SELECT count(*) AS n FROM bulk_probe {predicate}"),
            &[],
        )
        .unwrap()
        .rows[0]["n"]
        .clone()
}

#[rstest::rstest]
#[case::sqlite(Some(Provider::SQLiteNative))]
#[case::encrypted(None)]
#[case::memory(Some(Provider::Memory))]
#[case::sqlite_kv(Some(Provider::SQLiteKeyValue))]
#[case::redb(Some(Provider::Redb))]
fn copy_text_primary_keys_across_private_batches(#[case] provider: Option<Provider>) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bulk.db");
    let allowance = 8 << 20;
    let open = || {
        provider.map_or_else(
            || {
                native_with_retention(
                    ManagedConnection::open_encrypted(&path, "generated bulk records").unwrap(),
                    VersionedSessionOptions {
                        retained_bytes: allowance,
                    },
                )
            },
            |provider| provider.open_with_retention(&path, allowance),
        )
    };
    let engine = open();
    engine
        .sql(
            "CREATE TABLE bulk_probe(key TEXT PRIMARY KEY, payload TEXT)",
            &[],
        )
        .unwrap();
    let reader = (!matches!(provider, Some(Provider::Memory))).then(|| {
        let reader = engine.new_session().unwrap();
        reader
            .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
            .unwrap();
        assert_eq!(count(&reader, ""), Value::Int(0));
        reader
    });

    let payload = "p".repeat(2048);
    let mut expected = String::new();
    let mut start = 0u32;
    engine.begin().unwrap();
    for end in [256, 512, 1024, 2048] {
        let offset = expected.len();
        for id in start..end {
            writeln!(expected, "key-{id:06}\t{payload}").unwrap();
        }
        assert_eq!(
            engine
                .copy_from("COPY bulk_probe FROM STDIN", &expected.as_bytes()[offset..])
                .unwrap(),
            u64::from(end - start)
        );
        engine.sql("SAVEPOINT before_duplicate", &[]).unwrap();
        let duplicate = format!("unused\ttransient\nkey-{:06}\tduplicate\n", end - 1);
        assert_eq!(
            engine
                .copy_from("COPY bulk_probe FROM STDIN", duplicate.as_bytes())
                .unwrap_err()
                .sqlstate(),
            Some("23505")
        );
        engine
            .sql(
                "ROLLBACK TO before_duplicate; RELEASE before_duplicate",
                &[],
            )
            .unwrap();
        assert_eq!(count(&engine, "WHERE key = 'unused'"), Value::Int(0));
        assert_eq!(count(&engine, ""), Value::Int(i64::from(end)));
        start = end;
    }
    engine.commit().unwrap();
    let engine = if let Some(reader) = reader {
        assert_eq!(count(&reader, ""), Value::Int(0));
        reader.commit().unwrap();
        assert_eq!(count(&reader, ""), Value::Int(i64::from(start)));
        drop(reader);
        drop(engine);
        open()
    } else {
        engine
    };
    let mut output = Vec::new();
    assert_eq!(
        engine
            .copy_to(
                "COPY (SELECT key, payload FROM bulk_probe ORDER BY key) TO STDOUT",
                &mut output
            )
            .unwrap(),
        u64::from(start)
    );
    assert_eq!(output.as_slice(), expected.as_bytes());
}
