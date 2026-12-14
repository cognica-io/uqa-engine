//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A container handle bounds the decompressed chunks it retains and the changes it holds.

use super::*;

const SMALL_CHUNK: usize = 512;
const ROWS: i64 = 700;

fn small_chunks(key: Option<&str>) -> OpenOptionsEntry {
    OpenOptionsEntry {
        compression: SQLiteCompressionOptions {
            codec: SQLiteCompressionCodec::Zstd,
            page_size: 512,
            chunk_pages: 1,
            level: 1,
        },
        key: key.map(str::to_owned),
        trusted_anchor: None,
        live_anchor: Arc::default(),
    }
}

fn default_chunks() -> OpenOptionsEntry {
    OpenOptionsEntry {
        compression: SQLiteCompressionOptions::default(),
        key: None,
        trusted_anchor: None,
        live_anchor: Arc::default(),
    }
}

fn pattern(chunk: usize, round: u8) -> Vec<u8> {
    let mut bytes = vec![round; SMALL_CHUNK];
    bytes[..8].copy_from_slice(&(chunk as u64).to_le_bytes());
    bytes
}

#[rstest::rstest]
#[case::plain(None)]
#[case::encrypted(Some("container I/O test"))]
fn a_chunk_read_reports_the_physical_compressed_payload(#[case] key: Option<&str>) {
    use std::{cell::Cell, rc::Rc};
    use uqa_storage::file_io::{test_support::during_next_transfer, FileOperation};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("chunks.db");
    let mut writer = ContainerFile::open(path.clone(), small_chunks(key)).unwrap();
    let expected = pattern(1, 42);
    writer.write_at(SMALL_CHUNK, &expected).unwrap();
    writer.flush().unwrap();
    drop(writer);

    let reader = ContainerFile::open(path.clone(), small_chunks(key)).unwrap();
    let entry = &reader.chunks[&1];
    assert_ne!(entry.flags & CHUNK_COMPRESSED, 0);
    assert!(entry.stored_len < expected.len());
    assert_ne!(entry.offset, SMALL_CHUNK as u64);
    let captured = Rc::new(Cell::new(None));
    let observed = Rc::clone(&captured);
    let decoded = during_next_transfer(
        &path,
        FileOperation::Read,
        move |offset, length| {
            observed.set(Some((offset, length)));
        },
        || reader.read_chunk_from_disk(1),
    )
    .unwrap();
    assert_eq!(decoded, expected);
    assert_eq!(captured.get(), Some((entry.offset, entry.stored_len)));
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; len];
    fill_random(&mut bytes).unwrap();
    bytes
}

fn row_count(connection: &rusqlite::Connection) -> i64 {
    connection
        .query_row("SELECT count(*) FROM rows", [], |row| row.get(0))
        .unwrap()
}

fn integrity(connection: &rusqlite::Connection) -> String {
    connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap()
}

fn open_rows(path: &Path, key: &str) -> rusqlite::Connection {
    register_database(path, SQLiteCompressionOptions::default(), Some(key)).unwrap();
    rusqlite::Connection::open_with_flags_and_vfs(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
        VFS_NAME,
    )
    .unwrap()
}

fn insert_rows(connection: &rusqlite::Connection) {
    // Each row carries an incompressible 32 KiB value, so the transaction exceeds both SQLite's page cache and the dirty budget.
    for id in 2..=ROWS {
        connection
            .execute("INSERT INTO rows VALUES (?1, randomblob(32768))", [id])
            .unwrap();
    }
}

fn journal(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push("-journal");
    PathBuf::from(name)
}

#[test]
fn reading_more_than_the_clean_budget_retains_only_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bounded-reads.uqac.sqlite3");
    let mut writer = ContainerFile::open(path.clone(), small_chunks(None)).unwrap();
    for chunk in 0..256 {
        writer
            .write_at(chunk * SMALL_CHUNK, &pattern(chunk, 1))
            .unwrap();
    }
    writer.flush().unwrap();
    drop(writer);

    let mut reader = ContainerFile::open(path, small_chunks(None)).unwrap();
    reader.set_memory_limits(8 * SMALL_CHUNK, DIRTY_CHUNK_PUBLISH_BYTES);
    let mut out = vec![0_u8; SMALL_CHUNK];
    for pass in 0..2 {
        for chunk in 0..256 {
            assert_eq!(
                reader.read_at(chunk * SMALL_CHUNK, &mut out).unwrap(),
                SMALL_CHUNK
            );
            assert_eq!(out, pattern(chunk, 1), "pass {pass}, chunk {chunk}");
            assert!(reader.cache.clean_bytes() <= 8 * SMALL_CHUNK);
        }
    }
    assert_eq!(reader.cache.len(), 8);
}

#[test]
fn changes_beyond_the_dirty_budget_are_published_before_the_final_flush() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bounded-writes.uqac.sqlite3");
    let key = Some("bounded writes credential");
    let mut container = ContainerFile::open(path.clone(), small_chunks(key)).unwrap();
    container.set_memory_limits(8 * SMALL_CHUNK, 16 * SMALL_CHUNK);
    for chunk in 0..256 {
        container
            .write_at(chunk * SMALL_CHUNK, &pattern(chunk, 2))
            .unwrap();
        assert!(container.cache.dirty_bytes() <= 16 * SMALL_CHUNK);
        assert!(container.cache.clean_bytes() <= 8 * SMALL_CHUNK);
    }
    assert!(container.generation > 1);
    container.flush().unwrap();
    let published = container.generation;
    drop(container);

    let mut reopened = ContainerFile::open(path, small_chunks(key)).unwrap();
    assert_eq!(reopened.generation, published);
    let mut out = vec![0_u8; SMALL_CHUNK];
    for chunk in 0..256 {
        reopened.read_at(chunk * SMALL_CHUNK, &mut out).unwrap();
        assert_eq!(out, pattern(chunk, 2), "chunk {chunk}");
    }
}

#[test]
fn compaction_keeps_the_clean_budget_and_the_live_contents() {
    use uqa_core::{io_usage::active::FileIOState, memory::ProductionControl};
    use uqa_storage::file_io::{
        registry_for_canonical_path, test_support::during_next_transfer, FileOperation,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("bounded-compaction.uqac.sqlite3");
    let mut container = ContainerFile::open(path.clone(), small_chunks(None)).unwrap();
    container.set_memory_limits(8 * SMALL_CHUNK, 64 * SMALL_CHUNK);
    let replacement = container.compaction_path();
    let database = registry_for_canonical_path(&path);
    let (record, captured) = std::sync::mpsc::channel();
    during_next_transfer(
        &replacement,
        FileOperation::Write,
        move |_, _| {
            let rows = database
                .snapshot(&ProductionControl::uncontrolled())
                .unwrap()
                .into_parts()
                .0;
            record.send(rows).unwrap();
        },
        || {
            for round in 1..=3_u8 {
                for chunk in 0..256 {
                    container
                        .write_at(chunk * SMALL_CHUNK, &pattern(chunk, round))
                        .unwrap();
                }
                container.flush().unwrap();
                assert!(container.cache.clean_bytes() <= 8 * SMALL_CHUNK);
            }
        },
    );
    let rows = captured
        .try_recv()
        .expect("compaction submitted a replacement-file write");
    let [row] = rows.as_slice() else {
        panic!("one active replacement-file write: {rows:?}")
    };
    assert_eq!(row.state, FileIOState::Submitted);
    let transfer = row.transfer.as_ref().unwrap();
    assert_eq!(transfer.path.as_ref(), replacement);
    assert_eq!((transfer.offset, transfer.length), (0, HEADER_SIZE));
    assert!(scan_chunk_record_generations(&path).len() < 3 * 256);
    assert!(!container.needs_compaction().unwrap());
    drop(container);

    let mut reopened = ContainerFile::open(path, small_chunks(None)).unwrap();
    let mut out = vec![0_u8; SMALL_CHUNK];
    for chunk in 0..256 {
        reopened.read_at(chunk * SMALL_CHUNK, &mut out).unwrap();
        assert_eq!(out, pattern(chunk, 3), "chunk {chunk}");
    }
}

#[test]
fn compaction_waits_until_stale_records_exceed_the_live_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proportional-compaction.uqac.sqlite3");
    let chunk_size = SQLiteCompressionOptions::default().chunk_size().unwrap();
    let chunks = 320;
    let mut container = ContainerFile::open(path.clone(), default_chunks()).unwrap();
    container
        .write_at(0, &random_bytes(chunk_size * chunks))
        .unwrap();
    container.flush().unwrap();
    let live_len = std::fs::metadata(&path).unwrap().len();

    // Rewriting 280 of 320 incompressible chunks leaves more than 8 MiB of stale records, which is still less than the live records.
    for chunk in 0..280 {
        container
            .write_at(chunk * chunk_size, &random_bytes(chunk_size))
            .unwrap();
    }
    container.flush().unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() - live_len > 8 * 1024 * 1024);
    assert_eq!(scan_chunk_record_generations(&path).len(), chunks + 280);

    for chunk in 280..chunks {
        container
            .write_at(chunk * chunk_size, &random_bytes(chunk_size))
            .unwrap();
    }
    container.flush().unwrap();
    assert_eq!(scan_chunk_record_generations(&path).len(), chunks);
    assert!(std::fs::metadata(&path).unwrap().len() <= live_len + 4096);
}

#[test]
fn a_transaction_larger_than_the_dirty_budget_commits_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large-commit.sqlite3");
    let key = "large commit credential";
    let mut connection = open_rows(&path, key);
    connection
        .execute_batch("CREATE TABLE rows (id INTEGER PRIMARY KEY, body BLOB NOT NULL); INSERT INTO rows VALUES (1, zeroblob(16))")
        .unwrap();
    let transaction = connection.transaction().unwrap();
    insert_rows(&transaction);
    transaction.commit().unwrap();
    assert_eq!(row_count(&connection), ROWS);
    drop(connection);

    let reopened = open_rows(&path, key);
    assert_eq!(row_count(&reopened), ROWS);
    assert_eq!(integrity(&reopened), "ok");
}

#[test]
fn an_interrupted_transaction_after_early_publication_rolls_back_from_its_journal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interrupted.sqlite3");
    let key = "interrupted transaction credential";
    let mut connection = open_rows(&path, key);
    connection
        .execute_batch("CREATE TABLE rows (id INTEGER PRIMARY KEY, body BLOB NOT NULL); INSERT INTO rows VALUES (1, zeroblob(16))")
        .unwrap();
    let committed = ContainerFile::load(path.clone(), Some(key))
        .unwrap()
        .generation;
    let transaction = connection.transaction().unwrap();
    insert_rows(&transaction);
    let published = ContainerFile::load(path.clone(), Some(key))
        .unwrap()
        .generation;
    assert!(published > committed);

    // The copies are what an interrupted process leaves: the main container with early-published pages and the hot journal that restores them.
    let copies = tempfile::tempdir().unwrap();
    let copy = copies.path().join("interrupted.sqlite3");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::copy(journal(&path), journal(&copy)).unwrap();
    let interrupted = copies.path().join("abandoned.sqlite3");
    std::fs::copy(&copy, &interrupted).unwrap();
    std::fs::copy(journal(&copy), journal(&interrupted)).unwrap();
    // A killed writer leaves the journal lock files as well as the journal itself. Without
    // them a read-only probe cannot open the journal and SQLite goes straight to exclusive.
    for (source, target) in locking::lock_paths(&journal(&path))
        .into_iter()
        .zip(locking::lock_paths(&journal(&interrupted)))
    {
        std::fs::copy(source, target).unwrap();
    }
    transaction.rollback().unwrap();
    assert_eq!(row_count(&connection), 1);
    assert_eq!(integrity(&connection), "ok");

    let recovered = open_rows(&copy, key);
    assert_eq!(row_count(&recovered), 1);
    assert_eq!(integrity(&recovered), "ok");
    assert!(!journal(&copy).exists());
    assert_recovery_with_another_reader(&interrupted, key);
}

fn assert_recovery_with_another_reader(copy: &Path, key: &str) {
    use std::{cell::Cell, rc::Rc};
    use uqa_storage::file_io::{test_support::during_next_transfer, FileOperation};

    let recovered = open_rows(copy, key);
    let second = Rc::new(open_rows(copy, key));
    second.busy_timeout(Duration::ZERO).unwrap();
    let journal = journal(copy).canonicalize().unwrap();
    let contender = Rc::clone(&second);
    let attempted = Rc::new(Cell::new(None));
    let outcome = Rc::clone(&attempted);
    let inspected = Rc::new(Cell::new(false));
    let entered = Rc::clone(&inspected);
    let other_journal = journal.clone();

    // Start a second SQLite read while the first reader authenticates the abandoned journal.
    // Neither reader can upgrade to exclusive if both keep a shared lock while doing that work.
    let rows = during_next_transfer(
        &journal,
        FileOperation::Read,
        move |_, _| {
            let result = during_next_transfer(
                &other_journal,
                FileOperation::Read,
                move |_, _| entered.set(true),
                || contender.query_row("SELECT count(*) FROM rows", [], |row| row.get::<_, i64>(0)),
            );
            outcome.set(Some(result));
        },
        || row_count(&recovered),
    );
    let error = attempted.take().expect("read the journal").unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    assert!(
        !inspected.get(),
        "a competing reader entered journal recovery"
    );
    assert_eq!(rows, 1);
    assert_eq!(row_count(&second), rows);
    assert_eq!(integrity(&recovered), "ok");
    assert!(!journal.exists());
}
