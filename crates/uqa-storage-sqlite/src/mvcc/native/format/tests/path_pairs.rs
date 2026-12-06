//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::mvcc::native::tests::{materialization::with, namespace_upgrade::preserved};
use crate::mvcc::native::use_original_document_columns;

const OLD_PAIRS: &str = "CREATE TABLE _graph_path_pairs (index_key TEXT NOT NULL, sequence_key TEXT NOT NULL, source_id INTEGER NOT NULL CHECK(source_id >= 0), target_id INTEGER NOT NULL CHECK(target_id >= 0), PRIMARY KEY(index_key, sequence_key, source_id, target_id)) WITHOUT ROWID";

#[rstest::rstest]
#[case::physical(false)]
#[case::native(true)]
fn graph_path_pair_upgrade_preserves_old_pairs_and_rolls_back_atomically(#[case] native: bool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("previous.db");
    let connection = ManagedConnection::open(&path).unwrap();
    let catalog = Catalog::open(connection.clone()).unwrap();
    catalog.save_path_index("paths", "[]").unwrap();
    catalog
        .save_path_index_pairs("paths", "[]", &[(3, 4)])
        .unwrap();
    catalog.finish_path_index_data("paths", "g", "[]").unwrap();
    drop(catalog);
    let control = StorageReadControl::with_limit(1 << 22);
    let namespace = native.then(|| {
        SQLiteRecordStore::for_native(&connection, &control)
            .unwrap()
            .native_namespace()
            .unwrap()
    });
    with(&connection, |sqlite| {
        let _permit = schema::WritePermit::acquire(sqlite)?;
        let tx = schema::begin(sqlite)?;
        tx.execute_batch("DROP TABLE _graph_path_pairs")?;
        tx.execute_batch(OLD_PAIRS)?;
        tx.execute(
            "INSERT INTO _graph_path_pairs VALUES('paths', '[]', 3, 4)",
            [],
        )?;
        if let Some(namespace) = namespace {
            install_family_guards(&tx, Family::GraphPathPairs)?;
            use_original_document_columns(&tx)?;
            tx.execute_batch("DROP TABLE _uqa_mvcc_native_format")?;
            tx.execute_batch(&format_definition(18))?;
            tx.execute(
                "INSERT INTO _uqa_mvcc_native_format VALUES(1,18,49,?1)",
                [namespace.as_bytes().as_slice()],
            )?;
            for action in ["INSERT", "UPDATE", "DELETE"] {
                tx.execute_batch(&schema::trigger(FORMAT_TABLE, action).1)?;
            }
            validate_format(&tx, 18)?;
        } else {
            tx.execute(
                "UPDATE _metadata SET value='50' WHERE key='schema_version'",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
    });
    let history = native.then(|| preserved(&connection));
    with(&connection, |sqlite| {
        let _permit = schema::WritePermit::acquire(sqlite)?;
        let tx = schema::begin(sqlite)?;
        if let Some(namespace) = namespace {
            assert_eq!(initialize_in(&tx, &control)?.namespace.0, namespace);
            validate_format(&tx, CURRENT_VERSION)?;
        } else {
            Catalog::migrate_storage_in(&tx)?;
        }
        assert_eq!(
            schema::definition_matches(&tx, "_graph_path_pairs", Catalog::PATH_PAIRS_SQL)?,
            Some(true)
        );
        tx.rollback()?;
        assert_eq!(
            schema::definition_matches(sqlite, "_graph_path_pairs", OLD_PAIRS)?,
            Some(true)
        );
        assert_eq!(
            sqlite.query_row(
                "SELECT count(*) FROM _graph_path_pairs WHERE source_id=3 AND target_id=4",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    });
    drop(connection);
    let connection = ManagedConnection::open(&path).unwrap();
    if let Some(history) = history {
        connection
            .bind_native_records(uqa_storage::mvcc::VersionedSessionOptions::default())
            .unwrap();
        assert_eq!(preserved(&connection), history);
    }
    let catalog = Catalog::open(connection).unwrap();
    assert!(catalog.path_index_data_is_current("paths", "[]").unwrap());
    catalog
        .save_path_index_pairs("paths", "[]", &[(3, u64::MAX), (u64::MAX, 4)])
        .unwrap();
    assert_eq!(
        catalog.path_index_pairs("paths", "[]", None, 4).unwrap(),
        [(3, 4), (3, u64::MAX), (u64::MAX, 4)]
    );
    catalog.drop_path_index("paths").unwrap();
    assert!(catalog
        .path_index_pairs("paths", "[]", None, 4)
        .unwrap()
        .is_empty());
}
