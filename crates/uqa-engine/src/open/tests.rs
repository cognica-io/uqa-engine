//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::sync::{mpsc, Arc, Barrier};
use std::time::Duration;

use uqa_core::Value;
use uqa_storage::ColumnStatsInput;
use uqa_storage_sqlite::SQLiteStorageBackend;
use uqa_storage_sqlite::{Catalog, ManagedConnection};

use super::Engine;
use crate::tests::native_storage;

mod cache_refresh;
mod catalog_positions;
mod command_catalog;
mod external_refresh;
mod internal_reads;
mod key_identities;
mod own_commits;
mod read_view;
mod resource_lifetime;
mod session_indexes;
mod session_stores;
mod vector_publication;

fn sqlite_data_version(engine: &Engine) -> u64 {
    engine
        .storage
        .backend
        .as_ref()
        .expect("persistent test engine")
        .change_version()
        .expect("read storage change version")
        .expect("file-backed database has a data version")
}

#[test]
fn independent_sessions_share_committed_catalog_allocations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared-catalog.db");
    let engine = Engine::open(&path).unwrap();
    engine.sql("CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT); INSERT INTO items VALUES (1, 'ready')", &[]).unwrap();
    engine.create_graph("shared_graph").unwrap();
    let session = engine.new_session().unwrap();
    let first = engine.try_table("items").unwrap().unwrap();
    let second = session.try_table("items").unwrap().unwrap();
    assert!(
        !Arc::ptr_eq(&first, &second),
        "physical handles must stay session-bound"
    );
    assert!(uqa_core::memory::RetainedValue::ptr_eq(
        &first.columns.generation(),
        &second.columns.generation()
    ));
    assert!(first
        .key_constraints
        .snapshot()
        .shares_definition(&second.key_constraints.snapshot()));
    assert!(uqa_core::memory::RetainedValue::ptr_eq(
        &engine.durable.schemas.snapshot(),
        &session.durable.schemas.snapshot()
    ));
    let graphs = engine.durable.graphs.snapshot();
    let session_graphs = session.durable.graphs.snapshot();
    assert_eq!(
        graphs.keys().collect::<Vec<_>>(),
        session_graphs.keys().collect::<Vec<_>>()
    );
    let graph = &graphs["shared_graph"];
    let session_graph = &session_graphs["shared_graph"];
    assert!(
        !Arc::ptr_eq(graph, session_graph),
        "physical graph handles must stay session-bound"
    );
    assert!(matches!(
        graph.as_ref(),
        uqa_graph::GraphStoreHandle::Persistent(_)
    ));
    assert!(matches!(
        session_graph.as_ref(),
        uqa_graph::GraphStoreHandle::Persistent(_)
    ));
    assert_eq!(
        session
            .sql("SELECT label FROM items WHERE id = 1", &[])
            .unwrap()
            .rows[0]["label"],
        Value::Str("ready".into())
    );
    assert!(
        uqa_core::memory::RetainedValue::ptr_eq(
            &first.columns.generation(),
            &session
                .try_table("items")
                .unwrap()
                .unwrap()
                .columns
                .generation()
        ),
        "first query must reuse its shared schema"
    );

    engine
        .sql(
            "BEGIN; ALTER TABLE items ADD COLUMN extra INTEGER; CREATE SCHEMA private_change",
            &[],
        )
        .unwrap();
    assert!(!session.catalog_read_view().has_schema("private_change"));
    assert_eq!(second.columns.read().len(), 2);
    engine.sql("ROLLBACK", &[]).unwrap();
    assert!(session.sql("SELECT extra FROM items", &[]).is_err());
    engine
        .sql("ALTER TABLE items ADD COLUMN committed INTEGER", &[])
        .unwrap();
    assert!(session.sql("SELECT committed FROM items", &[]).is_ok());
}

#[test]
fn session_created_during_parent_transaction_never_inherits_private_catalog() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("transaction-session.db")).unwrap();
    engine.sql("CREATE TABLE stable (id INTEGER)", &[]).unwrap();
    engine
        .sql("BEGIN; CREATE TABLE private_table (id INTEGER)", &[])
        .unwrap();
    let session = engine.new_session().unwrap();
    session.sql("SELECT * FROM stable", &[]).unwrap();
    assert!(session.sql("SELECT * FROM private_table", &[]).is_err());
    engine.sql("ROLLBACK", &[]).unwrap();
}

#[test]
fn new_session_does_not_inherit_temporary_catalog_objects() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("temporary-session.db")).unwrap();
    engine
        .sql(
            "CREATE TABLE stable (id INTEGER); CREATE TEMP TABLE private_temp (id INTEGER)",
            &[],
        )
        .unwrap();
    let session = engine.new_session().unwrap();
    assert!(session.sql("SELECT * FROM stable", &[]).is_ok());
    assert!(session.sql("SELECT * FROM private_temp", &[]).is_err());
}

#[test]
fn contended_transaction_stack_does_not_hide_autocommit_data_generation() {
    let engine = Arc::new(Engine::new());
    let initial_epoch = engine
        .epochs
        .table_data
        .published
        .load(std::sync::atomic::Ordering::Acquire);
    let locked = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));

    let holder_engine = Arc::clone(&engine);
    let holder_locked = Arc::clone(&locked);
    let holder_release = Arc::clone(&release);
    let holder = std::thread::spawn(move || {
        let _guard = holder_engine.session.transactions.lock();
        holder_locked.wait();
        holder_release.wait();
    });
    locked.wait();

    let (done_tx, done_rx) = mpsc::channel();
    let notifier_engine = Arc::clone(&engine);
    let notifier = std::thread::spawn(move || {
        notifier_engine.note_table_data_changed();
        done_tx.send(()).unwrap();
    });
    assert!(done_rx.recv_timeout(Duration::from_millis(50)).is_err());
    release.wait();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    holder.join().unwrap();
    notifier.join().unwrap();

    assert_eq!(
        engine
            .epochs
            .table_data
            .published
            .load(std::sync::atomic::Ordering::Acquire),
        initial_epoch + 1
    );
    assert!(!engine
        .epochs
        .table_data
        .dirty
        .load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn initial_restore_eagerly_loads_column_statistics() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("eager-column-statistics.db");
    {
        let engine = Engine::open(&path).unwrap();
        engine
            .sql(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, val INTEGER); \
                 INSERT INTO t (id, val) VALUES (1, 10)",
                &[],
            )
            .unwrap();
    }

    let connection = ManagedConnection::open(&path).unwrap();
    let catalog = native_storage::catalog(connection.clone()).unwrap();
    catalog
        .save_column_stats(ColumnStatsInput::basic(
            "public.t", "val", 1, 0, None, None, 999,
        ))
        .unwrap();
    let engine = Engine::from_persistent_backends(
        Arc::new(catalog),
        Arc::new(SQLiteStorageBackend::new(connection)),
    )
    .unwrap();

    let table = engine
        .storage
        .tables
        .read()
        .values()
        .next()
        .cloned()
        .expect("restored table");
    assert_eq!(table.column_stats.read()["val"].row_count, 999);
}

#[rstest::rstest]
#[case::without_fts(false)]
#[case::with_legacy_fts(true)]
fn initial_restore_promotes_legacy_column_keys_to_named_constraints(#[case] legacy_fts: bool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy-column-keys.db");
    {
        let engine = native_storage::legacy_engine(&path);
        engine
            .sql(
                "CREATE TABLE legacy_jobs (\
                 job_id TEXT PRIMARY KEY, message_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL)",
                &[],
            )
            .unwrap();
        engine
            .sql(
                "INSERT INTO legacy_jobs VALUES ('job-1', 'message-1', 'old')",
                &[],
            )
            .unwrap();
    }

    // Old catalogs kept these declarations only in the per-column flags and
    // had no typed table-key entries to carry durable constraint names.
    {
        let catalog = Catalog::open(ManagedConnection::open(&path).unwrap()).unwrap();
        let mut table = catalog
            .load_tables()
            .unwrap()
            .into_iter()
            .find(|table| table.relation.name == "legacy_jobs")
            .unwrap();
        let columns: Vec<uqa_sql::ast::ColumnDef> =
            serde_json::from_str(&table.columns_json).unwrap();
        assert!(columns.iter().any(|column| column.primary_key));
        assert!(columns.iter().any(|column| column.unique));
        table.constraints_json =
            serde_json::to_string(&uqa_sql::ast::TableConstraintSet::default()).unwrap();
        if legacy_fts {
            // Predecessor document fields have no analyzer binding descriptor. Restoring one rebuilds its index and saves the table before owned key names have migrated.
            table.fts_fields.push("payload".into());
        }
        catalog.save_table(&table).unwrap();
        // Historical column-only keys predate the owned-index registry as well. Retaining current owner identities would construct a corrupt current catalog instead of the legacy input.
        catalog
            .drop_catalog_indexes_for_table(&table.relation.qualified_name())
            .unwrap();
        catalog
            .delete_metadata("sql_index_registry_version")
            .unwrap();
    }

    {
        let engine = Engine::open(&path).unwrap();
        let constraints = engine.try_key_constraints("legacy_jobs").unwrap();
        assert_eq!(constraints.len(), 2);
        assert!(constraints.iter().any(|constraint| {
            constraint.kind == uqa_sql::ast::TableKeyConstraintKind::PrimaryKey
                && constraint.columns == ["job_id"]
                && constraint.name.as_deref() == Some("legacy_jobs_pkey")
        }));
        assert!(constraints.iter().any(|constraint| {
            constraint.kind == uqa_sql::ast::TableKeyConstraintKind::Unique
                && constraint.columns == ["message_id"]
                && constraint.name.as_deref() == Some("legacy_jobs_message_id_key")
        }));
        if legacy_fts {
            let rows = engine
                .sql(
                    "SELECT job_id FROM legacy_jobs WHERE text_match(payload, 'old')",
                    &[],
                )
                .unwrap();
            assert_eq!(rows.rows.len(), 1);
            assert_eq!(rows.rows[0]["job_id"], Value::Str("job-1".into()));
        }
        engine
            .sql(
                "INSERT INTO legacy_jobs VALUES ('job-2', 'message-1', 'new') \
                 ON CONFLICT (message_id) DO UPDATE SET payload = EXCLUDED.payload",
                &[],
            )
            .unwrap();
    }

    let reopened = Engine::open(&path).unwrap();
    let rows = reopened
        .sql("SELECT job_id, payload FROM legacy_jobs", &[])
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["job_id"], Value::Str("job-1".into()));
    assert_eq!(rows.rows[0]["payload"], Value::Str("new".into()));
    reopened.sql("DROP TABLE legacy_jobs", &[]).unwrap();
}

#[test]
fn independently_opened_backend_pairs_share_row_locks_for_the_same_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared-backend-row-locks.db");
    let seed = Engine::open(&path).unwrap();
    seed.sql("CREATE TABLE t (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    seed.sql("INSERT INTO t VALUES (1)", &[]).unwrap();
    drop(seed);

    let open_engine = || {
        let connection = ManagedConnection::open(&path).unwrap();
        let catalog = Arc::new(native_storage::catalog(connection.clone()).unwrap());
        let backend = Arc::new(SQLiteStorageBackend::new(connection));
        Engine::from_persistent_backends(catalog, backend).unwrap()
    };
    let holder = open_engine();
    let contender = open_engine();
    holder.sql("BEGIN", &[]).unwrap();
    holder
        .sql("SELECT id FROM t WHERE id = 1 FOR UPDATE", &[])
        .unwrap();
    let error = contender
        .sql("SELECT id FROM t WHERE id = 1 FOR UPDATE NOWAIT", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("55P03"));
    holder.sql("ROLLBACK", &[]).unwrap();
}

#[test]
fn backend_pair_wait_rechecks_through_an_independent_committed_session() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backend-pair-committed-recheck.db");
    let seed = Engine::open(&path).unwrap();
    seed.sql("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)", &[])
        .unwrap();
    seed.sql("INSERT INTO t VALUES (1, 0)", &[]).unwrap();
    drop(seed);

    let open_engine = || {
        let connection = ManagedConnection::open(&path).unwrap();
        let catalog = Arc::new(native_storage::catalog(connection.clone()).unwrap());
        let backend = Arc::new(SQLiteStorageBackend::new(connection));
        Engine::from_persistent_backends(catalog, backend).unwrap()
    };
    let holder = open_engine();
    let waiter = open_engine();
    holder.sql("BEGIN", &[]).unwrap();
    holder.sql("UPDATE t SET v = 99 WHERE id = 1", &[]).unwrap();

    let (done_tx, done_rx) = mpsc::channel();
    let waiting_thread = std::thread::spawn(move || {
        done_tx
            .send(waiter.sql("SELECT v FROM t WHERE id = 1 FOR UPDATE", &[]))
            .unwrap();
    });
    assert!(done_rx.recv_timeout(Duration::from_millis(150)).is_err());
    holder.sql("COMMIT", &[]).unwrap();
    let result = done_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    waiting_thread.join().unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].get("v"), Some(&Value::Int(99)));
}

#[test]
fn pinned_and_rollback_reload_do_not_consume_late_legacy_sequences() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("late-legacy-sequence.db")).unwrap();
    let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
    let legacy = r#"{"late":{"start":7,"increment":2,"current":5}}"#;
    catalog
        .set_metadata(crate::SEQUENCES_METADATA_KEY, legacy)
        .unwrap();
    let before = sqlite_data_version(&engine);

    engine.begin_implicit_statement_transaction(true).unwrap();
    assert_eq!(sqlite_data_version(&engine), before);
    engine.rollback().unwrap();

    assert_eq!(sqlite_data_version(&engine), before);
    assert_eq!(
        catalog
            .get_metadata(crate::SEQUENCES_METADATA_KEY)
            .unwrap()
            .as_deref(),
        Some(legacy)
    );
    assert_eq!(catalog.load_sequence_rows().unwrap().len(), 0);
}

#[test]
fn new_session_does_not_repeat_open_time_catalog_migrations() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("new-session-migration.db")).unwrap();
    let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
    let legacy = r#"{"late":{"start":7,"increment":2,"current":5}}"#;
    catalog
        .set_metadata(crate::SEQUENCES_METADATA_KEY, legacy)
        .unwrap();
    let before = sqlite_data_version(&engine);

    let session = engine.new_session().unwrap();
    session.sql("SELECT 1", &[]).unwrap();

    assert_eq!(sqlite_data_version(&engine), before);
    assert_eq!(
        catalog
            .get_metadata(crate::SEQUENCES_METADATA_KEY)
            .unwrap()
            .as_deref(),
        Some(legacy)
    );
    assert_eq!(catalog.load_sequence_rows().unwrap().len(), 0);
}

#[test]
fn pinned_reload_preserves_a_dropped_public_schema_without_repairing_it() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("missing-public.db")).unwrap();
    let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
    catalog.drop_schema("public").unwrap();
    let before = sqlite_data_version(&engine);

    engine.begin_implicit_statement_transaction(true).unwrap();
    engine.rollback().unwrap();

    assert_eq!(sqlite_data_version(&engine), before);
    assert!(!catalog
        .load_schemas()
        .unwrap()
        .iter()
        .any(|s| s == "public"));
}

#[test]
fn legacy_fts_repair_is_one_time_and_reload_remains_read_only() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("one-time-fts-repair.db");
    {
        let engine = native_storage::legacy_engine(&path);
        engine
            .sql(
                "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT); \
                 INSERT INTO docs (id, body) VALUES (1, 'one-time repair'); \
                 CREATE INDEX docs_body_gin ON docs USING gin (body)",
                &[],
            )
            .unwrap();
    }
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DELETE FROM _occurrence_clusters; DELETE FROM _occurrence_documents; DELETE FROM _occurrence_lengths; DELETE FROM _occurrence_fields; DELETE FROM _occurrence_formats; UPDATE _metadata SET value = '47' WHERE key = 'schema_version'; DROP TABLE _posting_clusters; \
             DROP TABLE _posting_documents; \
             DROP TABLE _doc_lengths; \
             DROP TABLE _field_stats;",
        )
        .unwrap();

    let engine = Engine::open(&path).unwrap();
    let hits = engine
        .sql("SELECT id FROM docs WHERE text_match(body, 'repair')", &[])
        .unwrap();
    assert_eq!(hits.rows[0].get("id"), Some(&Value::Int(1)));

    let after_initial_repair = sqlite_data_version(&engine);
    assert_eq!(
        engine
            .epochs
            .seen_storage_change_version
            .load(std::sync::atomic::Ordering::Acquire),
        after_initial_repair,
        "initial repair was committed after the monitor baseline"
    );

    engine.begin_implicit_statement_transaction(true).unwrap();
    engine.commit().unwrap();
    assert_eq!(
        sqlite_data_version(&engine),
        after_initial_repair,
        "pinned catalog reload repeated the FTS repair"
    );

    let external = native_storage::catalog(ManagedConnection::open(&path).unwrap()).unwrap();
    external.set_metadata("reload_probe", "1").unwrap();
    let external_commit = sqlite_data_version(&engine);
    engine.synchronize_catalog_registries().unwrap();
    assert_eq!(
        sqlite_data_version(&engine),
        external_commit,
        "external-commit refresh repeated the FTS repair"
    );
    engine
        .sql(
            "ALTER TABLE docs RENAME COLUMN body TO caption; ALTER TABLE docs DROP COLUMN caption",
            &[],
        )
        .unwrap();
}
