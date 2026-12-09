//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;
use std::{
    path::Path,
    sync::{mpsc::channel, Arc},
    time::Duration,
};
use uqa_core::Value;
use uqa_storage::file_io::{test_support::during_next_transfer, FileOperation};
use uqa_storage_sqlite::SQLiteCompressionOptions;

fn inspect_submitted_read<T: Send>(
    path: &Path,
    read: impl FnOnce() -> T + Send,
    inspect: impl FnOnce(u64, usize),
) -> T {
    let (issued, submitted) = channel();
    let (release, resume) = channel();
    let wait = Duration::from_secs(30);
    std::thread::scope(|scope| {
        let reading = scope.spawn(move || {
            during_next_transfer(
                path,
                FileOperation::Read,
                move |offset, length| {
                    // The callback may run inside a C VFS method. Return normally even if the observer fails.
                    let _ = issued.send((offset, length));
                    let _ = resume.recv_timeout(wait);
                },
                read,
            )
        });
        let (offset, length) = submitted
            .recv_timeout(wait)
            .expect("provider issued a database-file read");
        inspect(offset, length);
        release
            .send(())
            .expect("observer completed during the submitted read");
        reading.join().unwrap()
    })
}

fn open_redb_with_small_cache(path: &Path) -> crate::Engine {
    let storage = uqa_storage_redb::RedbStorage::open_with_page_cache(path, 32 * 1024).unwrap();
    crate::Engine::from_persistent_provider(Arc::new(storage)).unwrap()
}

fn open_compressed_sqlite_kv(path: &Path) -> crate::Engine {
    let connection = uqa_storage_sqlite::ManagedConnection::open_compressed(
        path,
        SQLiteCompressionOptions::default(),
    )
    .unwrap();
    let storage = uqa_storage_sqlite::SQLiteKeyValueStorage::from_connection(connection).unwrap();
    crate::Engine::from_persistent_provider(Arc::new(storage)).unwrap()
}

#[rstest::rstest]
#[case::sqlite_native(|path: &Path| Provider::SQLiteNative.open(path))]
#[case::sqlite_kv(|path: &Path| Provider::SQLiteKeyValue.open(path))]
#[case::redb(open_redb_with_small_cache)]
#[case::compressed_sqlite_native(|path: &Path| crate::Engine::open_compressed(path, SQLiteCompressionOptions::default()).unwrap())]
#[case::compressed_sqlite_kv(open_compressed_sqlite_kv)]
fn active_io_reports_a_peer_physical_read_and_releases_its_slot(
    #[case] open: fn(&Path) -> crate::Engine,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("io.db");
    {
        let init = open(&path);
        init.sql("CREATE TABLE file_input(id integer, payload text);
                  INSERT INTO file_input SELECT i, repeat(i::text, 2048) FROM generate_series(1,128) AS s(i)", &[]).unwrap();
    }
    let owner = open(&path);
    let observer = owner.new_session().unwrap();
    let pid = owner.backend_process_id();
    let view = format!("SELECT * FROM pg_catalog.pg_aios WHERE pid={pid}");
    let function = format!("SELECT * FROM pg_catalog.pg_get_aios() WHERE pid={pid}");
    observer.sql("BEGIN", &[]).unwrap();
    assert!(observer.sql(&view, &[]).unwrap().rows.is_empty());
    assert!(observer.sql(&function, &[]).unwrap().rows.is_empty());

    let read = inspect_submitted_read(&path, move || owner.sql(
        "SELECT sum(octet_length(payload)) AS bytes FROM file_input",
        &[],
    ), |offset, length| {
        let observed = observer.sql(&view, &[]).unwrap();
        let called = observer.sql(&function, &[]).unwrap();
        assert_eq!(observed.rows, called.rows);
        let [row] = observed.rows.as_slice() else {
            panic!("expected one submitted read: {:?}", observed.rows)
        };
        assert_eq!(row["pid"], Value::Int(i64::from(pid)));
        assert!(matches!(row["io_id"], Value::Int(id) if id >= 0));
        assert!(matches!(row["io_generation"], Value::Int(generation) if generation >= 0));
        assert_eq!(row["state"], Value::Str("SUBMITTED".into()));
        assert_eq!(row["operation"], Value::Str("readv".into()));
        assert_eq!(row["off"], Value::Int(offset.try_into().unwrap()));
        assert_eq!(row["length"], Value::Int(length.try_into().unwrap()));
        assert_eq!(row["target"], Value::Str("smgr".into()));
        assert_eq!(row["handle_data_len"], Value::Int(0));
        assert_eq!(row["raw_result"], Value::Null);
        assert_eq!(row["result"], Value::Str("UNKNOWN".into()));
        assert!(
            matches!(&row["target_desc"], Value::Str(description) if description.contains(path.to_str().unwrap()))
        );
        for flag in ["f_sync", "f_localmem", "f_buffered"] {
            assert_eq!(row[flag], Value::Bool(true));
        }
    }).unwrap();
    assert!(matches!(read.rows[0]["bytes"], Value::Int(bytes) if bytes > 0));
    assert!(observer.sql(&view, &[]).unwrap().rows.is_empty());
    observer.sql("COMMIT", &[]).unwrap();
}

#[test]
fn a_native_open_without_a_sql_backend_is_visible_only_in_its_database() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let path = root.join("observed.db");
    let db = Provider::SQLiteNative.open(&path);
    let other = Provider::SQLiteNative.open(&root.join("other.db"));
    let query = "SELECT pid, state, off, length FROM pg_catalog.pg_aios WHERE pid IS NULL";
    for engine in [&db, &other] {
        engine.sql("BEGIN", &[]).unwrap();
        assert!(engine.sql(query, &[]).unwrap().rows.is_empty());
    }
    inspect_submitted_read(
        &path,
        || uqa_storage_sqlite::ManagedConnection::open(&path).map(drop),
        |offset, length| {
            let observed = db.sql(query, &[]).unwrap();
            let [row] = observed.rows.as_slice() else {
                panic!(
                    "expected the independent connection's submitted file read: {:?}",
                    observed.rows
                );
            };
            assert_eq!(row["pid"], Value::Null);
            assert_eq!(row["state"], Value::Str("SUBMITTED".into()));
            assert_eq!(row["off"], Value::Int(offset.try_into().unwrap()));
            assert_eq!(row["length"], Value::Int(length.try_into().unwrap()));
            assert!(other.sql(query, &[]).unwrap().rows.is_empty());
        },
    )
    .unwrap();
    assert!(db.sql(query, &[]).unwrap().rows.is_empty());
    for engine in [&db, &other] {
        engine.sql("COMMIT", &[]).unwrap();
    }
}
