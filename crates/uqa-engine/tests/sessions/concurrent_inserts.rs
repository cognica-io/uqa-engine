//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent sessions must preserve every successfully inserted row.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use uqa_core::Value;
use uqa_engine::{Engine, SQLFunctionOptions, SQLFunctionVolatility};

#[path = "concurrent_inserts/processes.rs"]
mod processes;

fn open_backend(path: &Path, backend: &str) -> Engine {
    match backend {
        "sqlite" => Engine::open(path).unwrap(),
        "compressed" => Engine::open_compressed(
            path,
            uqa_storage_sqlite::SQLiteCompressionOptions::default(),
        )
        .unwrap(),
        "redb" => Engine::from_persistent_provider(Arc::new(
            uqa_storage_redb::RedbStorage::open(path).unwrap(),
        ))
        .unwrap(),
        "serialized" => {
            let connection = uqa_storage_sqlite::ManagedConnection::open(path).unwrap();
            Engine::from_persistent_backends(
                Arc::new(uqa_storage_sqlite::Catalog::open(connection.clone()).unwrap()),
                Arc::new(uqa_storage_sqlite::SQLiteStorageBackend::new(connection)),
            )
            .unwrap()
        }
        _ => unreachable!(),
    }
}

fn read_rows(reader: &Engine) -> Vec<BTreeMap<String, Value>> {
    reader
        .sql(
            "SELECT key, _doc_id AS doc_id, ctid::text AS location FROM items ORDER BY key",
            &[],
        )
        .unwrap()
        .rows
}

fn concurrent_rows(first: Engine, second: Engine, command: &str) -> Vec<BTreeMap<String, Value>> {
    concurrent_row_batches(first, second, command, 1)
}

fn concurrent_row_batches(
    first: Engine,
    second: Engine,
    command: &str,
    rows_per_writer: usize,
) -> Vec<BTreeMap<String, Value>> {
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    for session in [&first, &second] {
        let entered_tx = entered_tx.clone();
        let release_rx = Arc::clone(&release_rx);
        session
            .register_scalar_function_with_options(
                "insert_checkpoint",
                SQLFunctionOptions::read_only(SQLFunctionVolatility::Volatile),
                move |_args: &[Value]| {
                    entered_tx.send(()).unwrap();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                    Ok(Value::Int(1))
                },
            )
            .unwrap();
    }
    let writers = [(first, "first"), (second, "second")]
        .into_iter()
        .map(|(session, key)| {
            let command = command.to_string();
            thread::spawn(move || {
                let result = session
                    .sql(
                        &command,
                        &[uqa_sql::SQLParam::Scalar(Value::Str(key.into()))],
                    )
                    .unwrap();
                assert_eq!(result.affected_rows, rows_per_writer as u64);
                assert_eq!(result.rows.len(), rows_per_writer);
                if session.transaction_depth() != 0 {
                    session.sql("COMMIT", &[]).unwrap();
                }
                result
                    .rows
                    .into_iter()
                    .enumerate()
                    .map(|(index, mut row)| {
                        let expected_key = if rows_per_writer == 1 {
                            key.to_string()
                        } else {
                            format!("{key}{}", index + 1)
                        };
                        assert_eq!(row["key"], Value::Str(expected_key));
                        assert_eq!(row.remove("checkpoint"), Some(Value::Int(1)));
                        row
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();
    // RETURNING runs after physical identity allocation, while both statements still hold the snapshot from before either row was committed.
    for _ in 0..2 {
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    for _ in 0..2 * rows_per_writer {
        release.send(()).unwrap();
    }
    let rows = writers
        .into_iter()
        .flat_map(|writer| writer.join().unwrap())
        .collect::<Vec<_>>();
    let ids = rows
        .iter()
        .map(|row| {
            let Value::Int(id) = row["doc_id"] else {
                panic!("expected physical document identity")
            };
            id
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), rows.len());
    let locations = rows
        .iter()
        .map(|row| {
            let Value::Str(location) = &row["location"] else {
                panic!("tuple address")
            };
            location.as_str()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(locations.len(), rows.len());
    rows
}

#[test]
fn text_primary_key_inserts_survive_concurrent_preparation_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("concurrent-text-primary-keys.db");
    let root = Engine::open(&path).unwrap();
    root.sql("CREATE TABLE items (key TEXT PRIMARY KEY)", &[])
        .unwrap();
    let first = root.new_session().unwrap();
    let second = root.new_session().unwrap();
    let expected = concurrent_rows(first, second, "INSERT INTO items VALUES ($1) RETURNING key, _doc_id AS doc_id, ctid::text AS location, insert_checkpoint() AS checkpoint");
    assert_eq!(read_rows(&root.new_session().unwrap()), expected);
    drop(root);
    assert_eq!(read_rows(&Engine::open(&path).unwrap()), expected);
}

#[test]
fn synthetic_identities_are_reserved_across_providers_and_insert_sources() {
    for backend in ["sqlite", "compressed", "redb", "serialized"] {
        for definition in [
            "key TEXT",
            "key TEXT PRIMARY KEY",
            "key TEXT, part INTEGER DEFAULT 0, PRIMARY KEY (key, part)",
        ] {
            for source in ["VALUES ($1)", "SELECT $1"] {
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("synthetic-identities.db");
                let root = open_backend(&path, backend);
                root.sql(&format!("CREATE TABLE items ({definition})"), &[])
                    .unwrap();
                let first = root.new_session().unwrap();
                let second = root.new_session().unwrap();
                let command = format!("INSERT INTO items (key) {source} RETURNING key, _doc_id AS doc_id, ctid::text AS location, insert_checkpoint() AS checkpoint");
                let expected = concurrent_rows(first, second, &command);
                assert_eq!(read_rows(&root.new_session().unwrap()), expected);
                drop(root);
                assert_eq!(read_rows(&open_backend(&path, backend)), expected);
            }
        }
    }
}

#[test]
fn independently_opened_engines_reserve_distinct_document_identities() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("independent-inserts.db");
    let root = Engine::open(&path).unwrap();
    root.sql("CREATE TABLE items (key TEXT PRIMARY KEY)", &[])
        .unwrap();
    let expected = concurrent_rows(
        Engine::open(&path).unwrap(),
        Engine::open(&path).unwrap(),
        "INSERT INTO items VALUES ($1) RETURNING key, _doc_id AS doc_id, ctid::text AS location, insert_checkpoint() AS checkpoint",
    );
    assert_eq!(read_rows(&root), expected);
    drop(root);
    assert_eq!(read_rows(&Engine::open(&path).unwrap()), expected);
}

#[test]
fn multi_row_identity_reservations_survive_snapshot_refresh_and_writer_promotion() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("multi-row-identities.db");
    let root = Engine::open(&path).unwrap();
    root.sql("CREATE TABLE items (key TEXT PRIMARY KEY)", &[])
        .unwrap();
    let first = root.new_session().unwrap();
    let second = root.new_session().unwrap();
    for session in [&first, &second] {
        session.sql("BEGIN; SAVEPOINT before_insert", &[]).unwrap();
    }
    let expected = concurrent_row_batches(first, second,
        "INSERT INTO items VALUES ($1 || '1'), ($1 || '2') RETURNING key, _doc_id AS doc_id, ctid::text AS location, insert_checkpoint() AS checkpoint", 2);
    assert_eq!(read_rows(&root.new_session().unwrap()), expected);
    drop(root);
    assert_eq!(read_rows(&Engine::open(&path).unwrap()), expected);
}

#[test]
fn identity_reservation_rechecks_commits_after_the_statement_snapshot() {
    for backend in ["sqlite", "redb", "serialized"] {
        for isolation in [None, Some("REPEATABLE READ"), Some("SERIALIZABLE")] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("committed-identity.db");
            let root = open_backend(&path, backend);
            root.sql(
                "CREATE TABLE items (key TEXT PRIMARY KEY, payload INTEGER)",
                &[],
            )
            .unwrap();
            let (entered, release) = super::register_blocking_scalar(&root, "before_identity");
            let session = root.new_session().unwrap();
            if let Some(isolation) = isolation {
                session
                    .sql(&format!("BEGIN ISOLATION LEVEL {isolation}"), &[])
                    .unwrap();
                assert_eq!(read_rows(&session).len(), 0);
            }
            let writer = thread::spawn(move || {
                let result = session.sql("INSERT INTO items VALUES ('second', before_identity()) RETURNING key, _doc_id AS doc_id, ctid::text AS location", &[]).unwrap();
                if isolation.is_some() {
                    session.sql("COMMIT", &[]).unwrap();
                }
                result.rows
            });
            entered.recv_timeout(Duration::from_secs(10)).unwrap();
            let mut expected = root
                .sql(
                    "INSERT INTO items VALUES ('first', 1) RETURNING key, _doc_id AS doc_id, ctid::text AS location",
                    &[],
                )
                .unwrap()
                .rows;
            release.send(()).unwrap();
            expected.extend(writer.join().unwrap());
            assert_ne!(expected[0]["doc_id"], expected[1]["doc_id"]);
            assert_ne!(expected[0]["location"], expected[1]["location"]);
            assert_eq!(read_rows(&root.new_session().unwrap()), expected);
            drop(root);
            assert_eq!(read_rows(&open_backend(&path, backend)), expected);
        }
    }
}

#[test]
fn serialized_tuple_floor_survives_out_of_order_commits_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out-of-order-tuple-commits.db");
    let root = open_backend(&path, "serialized");
    root.sql("CREATE TABLE items (key INTEGER PRIMARY KEY)", &[])
        .unwrap();
    let (entered, release) = super::register_blocking_scalar(&root, "after_reservation");
    let first = root.new_session().unwrap();
    let lower = thread::spawn(move || {
        let result = first
            .sql(
                "INSERT INTO items VALUES (1) RETURNING ctid::text AS location, after_reservation()",
                &[],
            )
            .unwrap();
        result.rows[0]["location"].clone()
    });
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = root.new_session().unwrap();
    let (committed, completion) = mpsc::channel();
    let higher = thread::spawn(move || {
        let result = second.sql(
            "INSERT INTO items VALUES (2) RETURNING ctid::text AS location",
            &[],
        );
        committed
            .send(result.map(|result| result.rows[0]["location"].clone()))
            .unwrap();
    });
    let second_commit = completion.recv_timeout(Duration::from_secs(10));
    release.send(()).unwrap();
    let lower = lower.join().unwrap();
    higher.join().unwrap();
    let higher = second_commit
        .expect("the later reservation can commit first")
        .unwrap();
    let rows = read_rows(&root);
    assert_eq!(rows[0]["location"], lower);
    assert_eq!(rows[1]["location"], higher);
    assert_ne!(lower, higher);
    root.sql("DELETE FROM items", &[]).unwrap();
    drop(root);
    let reopened = open_backend(&path, "serialized");
    let result = reopened
        .sql(
            "INSERT INTO items VALUES (3) RETURNING ctid > $1::tid AND ctid > $2::tid AS advanced",
            &[
                uqa_sql::SQLParam::Scalar(lower),
                uqa_sql::SQLParam::Scalar(higher),
            ],
        )
        .unwrap();
    assert_eq!(result.rows[0]["advanced"], Value::Bool(true));
}

#[test]
fn failed_and_rolled_back_inserts_preserve_rows_and_durable_identity_progress() {
    for backend in ["sqlite", "compressed", "redb", "serialized"] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rolled-back-identities.db");
        let root = open_backend(&path, backend);
        root.sql("CREATE TABLE items (key TEXT PRIMARY KEY)", &[])
            .unwrap();
        root.register_scalar_function_with_options(
            "fail_after_identity",
            SQLFunctionOptions::read_only(SQLFunctionVolatility::Volatile),
            |_args: &[Value]| {
                Err(uqa_sql::SQLError::Internal(
                    "injected RETURNING failure".into(),
                ))
            },
        )
        .unwrap();
        let session = root.new_session().unwrap();
        let error = session
            .sql(
                "INSERT INTO items VALUES ('failed') RETURNING fail_after_identity()",
                &[],
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("injected RETURNING failure"),
            "{backend}: {error}"
        );
        assert_eq!(read_rows(&root).len(), 0);
        let rolled_back = session.sql("BEGIN; SAVEPOINT before_insert; INSERT INTO items VALUES ('rolled_back') RETURNING _doc_id AS doc_id", &[]).unwrap();
        let retained_id = if backend == "serialized" { 1 } else { 2 };
        assert_eq!(rolled_back.rows[0]["doc_id"], Value::Int(retained_id));
        session
            .sql("ROLLBACK TO before_insert; COMMIT", &[])
            .unwrap();
        let replacement = root
            .new_session()
            .unwrap()
            .sql(
                "INSERT INTO items VALUES ('kept') RETURNING key, _doc_id AS doc_id, ctid::text AS location",
                &[],
            )
            .unwrap();
        let retained_id = if backend == "serialized" { 1 } else { 3 };
        assert_eq!(replacement.rows[0]["doc_id"], Value::Int(retained_id));
        assert_eq!(read_rows(&root), replacement.rows);
        drop(session);
        drop(root);
        assert_eq!(read_rows(&open_backend(&path, backend)), replacement.rows);
    }
}

#[test]
fn reopened_serialized_rows_have_fresh_headers_after_an_aborted_private_update() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("aborted-physical-address.db");
    let engine = open_backend(&path, "serialized");
    engine
        .sql(
            "CREATE TABLE items (id integer PRIMARY KEY, n integer)",
            &[],
        )
        .unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    let abandoned = engine
        .sql("INSERT INTO items VALUES (1, 1) RETURNING ctid", &[])
        .unwrap()
        .rows
        .remove(0);
    engine
        .sql("UPDATE items SET n=2 WHERE id=1; ROLLBACK", &[])
        .unwrap();
    drop(engine);
    let reopened = open_backend(&path, "serialized");
    reopened
        .sql("INSERT INTO items VALUES (2, 2)", &[])
        .unwrap();
    let row = reopened
        .sql("SELECT id, ctid, xmax FROM items", &[])
        .unwrap()
        .rows
        .remove(0);
    assert_eq!(row["id"], Value::Int(2));
    assert_ne!(row["ctid"], abandoned["ctid"]);
    assert_eq!(row["xmax"], Value::Int(0));
}
