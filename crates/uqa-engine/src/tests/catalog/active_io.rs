//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;
use std::{
    sync::{mpsc::channel, Arc},
    time::Duration,
};
use uqa_core::Value;
use uqa_storage::file_io::{test_support::during_next_transfer, FileOperation};

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn active_io_reports_a_peer_physical_read_and_releases_its_slot(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("io.db");
    {
        let init = provider.open(&path);
        init.sql("CREATE TABLE file_input(id integer, payload text);
                  INSERT INTO file_input SELECT i, repeat(i::text, 2048) FROM generate_series(1,128) AS s(i)", &[]).unwrap();
    }
    let owner = match provider {
        Provider::Redb => crate::Engine::from_persistent_provider(Arc::new(
            uqa_storage_redb::RedbStorage::open_with_page_cache(&path, 32 * 1024).unwrap(),
        ))
        .unwrap(),
        _ => provider.open(&path),
    };
    let observer = owner.new_session().unwrap();
    let pid = owner.backend_process_id();
    let view = format!("SELECT * FROM pg_catalog.pg_aios WHERE pid={pid}");
    let function = format!("SELECT * FROM pg_catalog.pg_get_aios() WHERE pid={pid}");
    observer.sql("BEGIN", &[]).unwrap();
    assert!(observer.sql(&view, &[]).unwrap().rows.is_empty());
    assert!(observer.sql(&function, &[]).unwrap().rows.is_empty());

    let (issued, submitted) = channel();
    let (release, resume) = channel();
    let wait = Duration::from_secs(30);
    std::thread::scope(|scope| {
        let path = &path;
        let reading = scope.spawn(move || {
            during_next_transfer(
                path,
                FileOperation::Read,
                move |offset, length| {
                    // The callback may run inside a C VFS method. It must return normally even if the observer fails.
                    let _ = issued.send((offset, length));
                    let _ = resume.recv_timeout(wait);
                },
                || {
                    owner.sql(
                        "SELECT sum(octet_length(payload)) AS bytes FROM file_input",
                        &[],
                    )
                },
            )
        });
        let (offset, length) = submitted
            .recv_timeout(wait)
            .expect("SQL issued a database-file read");
        let observed = observer.sql(&view, &[]).unwrap();
        let called = observer.sql(&function, &[]).unwrap();
        release.send(()).unwrap();
        let read = reading.join().unwrap().unwrap();
        assert!(matches!(read.rows[0]["bytes"], Value::Int(bytes) if bytes > 0));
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
    });
    assert!(observer.sql(&view, &[]).unwrap().rows.is_empty());
    observer.sql("COMMIT", &[]).unwrap();
}
