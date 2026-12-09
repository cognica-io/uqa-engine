//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Engine, PortalSnapshotProbeStore};
use crate::tests::providers::Provider;
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};
use uqa_core::Value;
use uqa_execution::catalog::activity::BackendActivitySource;
use uqa_sql::{
    catalog::backend_progress::{
        vacuum::{Parameter, Phase},
        ProgressCommand,
    },
    ResultRow, SQLParam,
};

fn observations(reader: &Engine, pid: i32) -> Vec<ResultRow> {
    reader
        .sql(
            "SELECT datname=current_database() AS db, relid='vacuumed'::regclass AS target,
                phase,heap_blks_total,heap_blks_scanned FROM pg_stat_progress_vacuum WHERE pid=$1",
            &[SQLParam::Scalar(Value::Int(i64::from(pid)))],
        )
        .unwrap()
        .rows
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn named_vacuum_collects_only_the_selected_document_history(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_retention(&directory.path().join("db"), 32 << 20);
    db.sql(
        "CREATE TABLE selected_heap(id integer PRIMARY KEY, n integer);
        CREATE TABLE other_heap(id integer PRIMARY KEY, n integer);
        INSERT INTO selected_heap VALUES (1,1); INSERT INTO other_heap VALUES (1,1)",
        &[],
    )
    .unwrap();
    let reader = db.new_session().unwrap();
    let population = || {
        reader
            .sql(
                "SELECT s.n AS s,o.n AS o FROM selected_heap s,other_heap o",
                &[],
            )
            .unwrap()
            .rows
    };
    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    let original = population();
    assert_eq!(
        (original[0]["s"].clone(), original[0]["o"].clone()),
        (Value::Int(1), Value::Int(1))
    );
    for n in [2, 3] {
        db.sql(
            &format!("UPDATE selected_heap SET n={n}; UPDATE other_heap SET n={n}"),
            &[],
        )
        .unwrap();
    }
    db.sql("VACUUM selected_heap", &[]).unwrap();
    assert_eq!(population(), original);
    reader.sql("COMMIT", &[]).unwrap();
    db.sql("VACUUM selected_heap", &[]).unwrap();
    let remaining = |name| {
        let name = db.lookup_visible_table_reference(name).unwrap().unwrap();
        let table = db.require_table(&name).unwrap();
        db.storage
            .backend
            .as_ref()
            .unwrap()
            .reclaim_relation_versions(
                &name,
                table.document_id_namespace(),
                uqa_storage::RelationVersionRange::Documents,
                &db.query_retention_control().unwrap(),
            )
            .unwrap()
            .expect("provider collects a document range")
    };
    assert_eq!(remaining("selected_heap"), 0);
    assert!(
        remaining("other_heap") > 0,
        "named VACUUM consumed the other table's history"
    );
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_cleanup_reclaims_selected_column_and_expression_histories(#[case] provider: Provider) {
    use uqa_storage::{RelationVersionRange, ValueIndexKey};
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_retention(&directory.path().join("db"), 32 << 20);
    for (table, prefix) in [("chosen", "c"), ("neighbor", "n")] {
        db.sql(
            &format!(
                "CREATE TABLE {table}(v integer);
            CREATE INDEX {prefix}_column ON {table}(v);
            CREATE INDEX {prefix}_expr ON {table}((v+1));
            INSERT INTO {table} VALUES (1)"
            ),
            &[],
        )
        .unwrap();
    }
    let reader = db.new_session().unwrap();
    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    let indexed = "SELECT v FROM chosen WHERE v + 1 = 2";
    let old = reader.sql(indexed, &[]).unwrap().rows;
    assert_eq!(old[0]["v"], Value::Int(1));
    for value in [2, 3] {
        db.sql(
            &format!("UPDATE chosen SET v={value}; UPDATE neighbor SET v={value}"),
            &[],
        )
        .unwrap();
    }
    db.sql("VACUUM (INDEX_CLEANUP ON) chosen", &[]).unwrap();
    assert_eq!(reader.sql(indexed, &[]).unwrap().rows, old);
    reader.sql("COMMIT", &[]).unwrap();

    let remaining = |table| {
        let name = db.lookup_visible_table_reference(table).unwrap().unwrap();
        let state = db.require_table(&name).unwrap();
        let backend = db.storage.backend.as_ref().unwrap();
        let mut fields = backend.btree_index_fields(&name).unwrap();
        fields.sort();
        assert!(
            matches!(&fields[..], [ValueIndexKey::Column(v), ValueIndexKey::Index(_)] if v == "v"),
            "{fields:?}"
        );
        fields
            .iter()
            .map(|field| {
                backend
                    .reclaim_relation_versions(
                        &name,
                        state.document_id_namespace(),
                        RelationVersionRange::BTreeEntries(field),
                        &db.query_retention_control().unwrap(),
                    )
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    db.sql("VACUUM (INDEX_CLEANUP OFF) chosen", &[]).unwrap();
    assert!(remaining("chosen").iter().all(|&count| count > 0));
    db.sql("UPDATE chosen SET v=4", &[]).unwrap();
    db.sql("UPDATE chosen SET v=5", &[]).unwrap();
    db.sql("VACUUM (INDEX_CLEANUP ON) chosen", &[]).unwrap();
    assert_eq!(remaining("chosen"), [0, 0]);
    assert!(remaining("neighbor").iter().all(|&count| count > 0));
    assert_eq!(
        db.sql("SELECT v FROM chosen WHERE v+1=6", &[])
            .unwrap()
            .rows[0]["v"],
        Value::Int(5)
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_publishes_the_scanned_relation_until_completion_or_cancellation(
    #[case] provider: Provider,
    #[values(false, true)] cancel: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let worker = Arc::new(provider.open(&directory.path().join("db")));
    worker.sql("CREATE TABLE vacuumed(id integer); INSERT INTO vacuumed VALUES (1),(2); ANALYZE vacuumed", &[]).unwrap();
    let clients = (!matches!(provider, Provider::Memory)).then(|| {
        let owner = worker.new_session().unwrap();
        let limited = worker.new_session().unwrap();
        limited.sql("SET ROLE pg_read_all_data", &[]).unwrap();
        (owner, limited)
    });
    let table = worker.table("vacuumed").unwrap().unwrap();
    let oid = table.relation_oids().relation;
    let mut probe = PortalSnapshotProbeStore::from_table(&worker, "vacuumed");
    let (pause, paused) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let resume = parking_lot::Mutex::new(Some(released));
    probe.after_id_batch = Some(Arc::new(move |_| {
        if let Some(resume) = resume.lock().take() {
            if pause.send(()).is_ok() {
                let _ = resume.recv();
            }
        }
    }));
    *table.document_store.write() = uqa_storage::StorageHandle::new(Box::new(probe));
    let pid = worker.backend_process_id();
    let token = worker.cancellation_token();
    let session = Arc::clone(&worker.session);
    let progress = || {
        session
            .activity(None, None)
            .unwrap()
            .status
            .command
            .progress
    };
    assert!(progress().is_none());
    let running = Arc::clone(&worker);
    let work = std::thread::spawn(move || running.sql("VACUUM vacuumed", &[]));
    paused
        .recv_timeout(Duration::from_secs(30))
        .expect("VACUUM to read its second page of document IDs");
    let active = progress().unwrap();
    let rows = clients
        .as_ref()
        .map(|(owner, limited)| (observations(owner, pid), observations(limited, pid)));
    if cancel {
        token.cancel();
    }
    release.send(()).unwrap();
    let result = work.join().unwrap();
    if cancel {
        assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
    } else {
        result.unwrap();
    }
    assert_eq!(
        (active.command, active.relation),
        (ProgressCommand::Vacuum, oid)
    );
    assert_eq!(
        active.parameters[Parameter::Phase as usize],
        Phase::ScanHeap as i64
    );
    assert_eq!(active.parameters[Parameter::HeapBlocksTotal as usize], 1);
    assert_eq!(active.parameters[Parameter::HeapBlocksScanned as usize], 1);
    assert!(progress().is_none());
    if let (Some((owner, limited)), Some((visible, masked))) = (&clients, rows) {
        assert_eq!((visible.len(), masked.len()), (1, 1));
        assert_eq!(visible[0]["db"], Value::Bool(true));
        assert_eq!(masked[0]["db"], Value::Bool(true));
        assert_eq!(visible[0]["target"], Value::Bool(true));
        assert_eq!(visible[0]["phase"], Value::Str("scanning heap".into()));
        for column in ["heap_blks_total", "heap_blks_scanned"] {
            assert_eq!(visible[0][column], Value::Int(1));
        }
        for column in ["target", "phase", "heap_blks_total", "heap_blks_scanned"] {
            assert_eq!(masked[0][column], Value::Null);
        }
        assert!(observations(owner, pid).is_empty());
        assert!(observations(limited, pid).is_empty());
    }
}
