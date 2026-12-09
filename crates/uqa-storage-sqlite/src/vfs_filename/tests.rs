//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ffi, path, CStr, Path};
use crate::{
    compressed_vfs, detect_database_file_format, observed_vfs, DatabaseFileFormat,
    ManagedConnection, SQLiteCompressionOptions,
};
use rusqlite::{Connection, OpenFlags};
use uqa_core::{io_usage::active::FileIOState, memory::ProductionControl};
use uqa_storage::file_io::{
    registry_for_canonical_path, test_support::during_next_transfer, FileOperation,
};

fn compressed(database: &Path, key: Option<&str>) -> Connection {
    compressed_vfs::register_database(database, SQLiteCompressionOptions::default(), key).unwrap();
    Connection::open_with_flags_and_vfs(database, OpenFlags::default(), compressed_vfs::VFS_NAME)
        .unwrap()
}

#[rstest::rstest]
#[case::rollback_journal("invoices-journal")]
#[case::wal("invoices-wal")]
#[case::shared_memory("invoices-shm")]
fn compressed_main_file_format_is_independent_of_its_name(#[case] name: &str) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join(name);
    let connection = compressed(&database, None);
    connection
        .execute_batch("CREATE TABLE items (id INTEGER); INSERT INTO items VALUES (42)")
        .unwrap();
    drop(connection);
    assert_eq!(
        detect_database_file_format(&database).unwrap(),
        DatabaseFileFormat::CompressedContainer { encrypted: false }
    );
    let connection = compressed(&database, None);
    let id: i64 = connection
        .query_row("SELECT id FROM items", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id, 42);
}

enum Journal {
    Rollback,
    WriteAhead,
}

#[rstest::rstest]
#[case::rollback_journal("invoices-journal")]
#[case::wal("invoices-wal")]
#[case::shared_memory("invoices-shm")]
fn existing_plain_database_reopens_by_format(#[case] name: &str) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join(name);
    let original = Connection::open(&database).unwrap();
    original
        .execute_batch("CREATE TABLE saved (n INTEGER); INSERT INTO saved VALUES (41)")
        .unwrap();
    drop(original);
    assert_eq!(
        detect_database_file_format(&database).unwrap(),
        DatabaseFileFormat::PlainSQLite
    );
    assert!(
        ManagedConnection::open_compressed(&database, SQLiteCompressionOptions::default()).is_err()
    );
    assert!(ManagedConnection::open_compressed_encrypted(
        &database,
        "file-key",
        SQLiteCompressionOptions::default()
    )
    .is_err());
    let automatic = ManagedConnection::open_auto(&database, None).unwrap();
    automatic
        .with(|sqlite| Ok(sqlite.execute_batch("UPDATE saved SET n = n + 1")?))
        .unwrap();
    drop(automatic);
    let plain = ManagedConnection::open(&database).unwrap();
    let value: i64 = plain
        .with(|sqlite| Ok(sqlite.query_row("SELECT n FROM saved", [], |row| row.get(0))?))
        .unwrap();
    assert_eq!(value, 42);
    assert_eq!(
        detect_database_file_format(&database).unwrap(),
        DatabaseFileFormat::PlainSQLite
    );
}

#[rstest::rstest]
#[case::native_rollback(false, None, Journal::Rollback)]
#[case::native_wal(false, None, Journal::WriteAhead)]
#[case::compressed(true, None, Journal::Rollback)]
#[case::encrypted_compressed(true, Some("private journal"), Journal::Rollback)]
fn database_observes_writes_to_its_actual_journal(
    #[case] is_compressed: bool,
    #[case] key: Option<&str>,
    #[case] journal: Journal,
) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().canonicalize().unwrap().join("invoices");
    let connection = if is_compressed {
        compressed(&database, key)
    } else {
        observed_vfs::open(&database, OpenFlags::default()).unwrap()
    };
    let mode = match journal {
        Journal::Rollback => "delete",
        Journal::WriteAhead => "wal",
    };
    let selected: String = connection
        .pragma_update_and_check(None, "journal_mode", mode, |row| row.get(0))
        .unwrap();
    assert_eq!(selected, mode);
    connection
        .execute_batch("CREATE TABLE items (id INTEGER)")
        .unwrap();
    // SAFETY: the live connection owns its main database filename and the journal and WAL names that SQLite derives from it. The owned path outlives these borrows.
    #[allow(unsafe_code)]
    let physical = unsafe {
        let main = ffi::sqlite3_db_filename(connection.handle(), c"main".as_ptr());
        assert!(!main.is_null());
        let name = match journal {
            Journal::Rollback => ffi::sqlite3_filename_journal(main),
            Journal::WriteAhead => ffi::sqlite3_filename_wal(main),
        };
        assert!(!name.is_null());
        path(CStr::from_ptr(name)).unwrap().to_owned()
    };
    let owner = registry_for_canonical_path(&database);
    let observer = owner.clone();
    let journal_alone = registry_for_canonical_path(&physical);
    let (send, receive) = std::sync::mpsc::channel();
    let count = during_next_transfer(
        &physical,
        FileOperation::Write,
        move |offset, length| {
            let control = ProductionControl::uncontrolled();
            let _ = send.send((
                offset,
                length,
                observer.snapshot(&control),
                journal_alone.snapshot(&control),
            ));
        },
        || connection.execute("INSERT INTO items VALUES (42)", []),
    );
    assert_eq!(count.unwrap(), 1);
    let (offset, length, rows, unrelated) =
        receive.try_recv().expect("SQLite wrote to its journal");
    let (rows, _memory) = rows.unwrap().into_parts();
    let [row] = rows.as_slice() else {
        panic!("one journal write expected, got {rows:?}")
    };
    let transfer = row.transfer.as_ref().unwrap();
    assert_eq!(row.state, FileIOState::Submitted);
    assert_eq!(transfer.path.as_ref(), physical);
    assert_eq!(
        (transfer.operation, transfer.offset, transfer.length),
        (FileOperation::Write, offset, length)
    );
    assert!(unrelated.unwrap().into_parts().0.is_empty());
    assert!(owner
        .snapshot(&ProductionControl::uncontrolled())
        .unwrap()
        .into_parts()
        .0
        .is_empty());
}
