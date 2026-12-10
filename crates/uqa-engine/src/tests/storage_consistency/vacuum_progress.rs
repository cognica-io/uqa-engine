//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Engine, PortalSnapshotProbeStore};
use crate::tests::providers::Provider;
use std::{
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use uqa_core::Value;
use uqa_execution::catalog::activity::{BackendActivitySource, CommandProgress};
use uqa_planner::statement_planning::PlannerStatisticsCatalog;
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
                phase,heap_blks_total,heap_blks_scanned,heap_blks_vacuumed,max_dead_tuple_bytes FROM pg_stat_progress_vacuum WHERE pid=$1",
            &[SQLParam::Scalar(Value::Int(i64::from(pid)))],
        )
        .unwrap()
        .rows
}

fn final_counters(progress: impl Fn() -> Option<Arc<CommandProgress>>) -> [i64; 4] {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(report) = progress().filter(|report| {
            report.parameters[Parameter::Phase as usize] == Phase::FinalCleanup as i64
        }) {
            return [
                Parameter::HeapBlocksTotal,
                Parameter::HeapBlocksScanned,
                Parameter::HeapBlocksVacuumed,
                Parameter::MaxDeadTupleBytes,
            ]
            .map(|slot| report.parameters[slot as usize]);
        }
        assert!(
            Instant::now() < deadline,
            "VACUUM did not reach final cleanup"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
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

fn remaining_index_history(db: &Engine, table: &str) -> Vec<u64> {
    use uqa_storage::{RelationVersionRange, ValueIndexKey};
    let name = db.lookup_visible_table_reference(table).unwrap().unwrap();
    let state = db.require_table(&name).unwrap();
    let control = db.query_retention_control().unwrap();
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
                    &control,
                )
                .unwrap()
                .unwrap()
        })
        .collect()
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_cleanup_reclaims_selected_column_and_expression_histories(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let tables = [("chosen", "c"), ("deferred", "d"), ("neighbor", "n")];
    {
        let db = provider.open_with_retention(&path, 32 << 20);
        for (table, prefix) in tables {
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
            db.sql(&format!("UPDATE {table} SET v=2"), &[]).unwrap();
            db.sql(&format!("UPDATE {table} SET v=3"), &[]).unwrap();
        }
        db.close().unwrap();
    }
    // Every reader of the reopened database starts at or after v=3. Hold that cutoff
    // across both VACUUM commands and their physical inspections.
    let db = provider.open_with_retention(&path, 32 << 20);
    let reader = db.new_session().unwrap();
    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    let indexed = "SELECT v FROM chosen WHERE v+1=4";
    let old = reader.sql(indexed, &[]).unwrap().rows;
    assert_eq!(old[0]["v"], Value::Int(3));
    for (table, _) in tables {
        db.sql(&format!("UPDATE {table} SET v=4"), &[]).unwrap();
        db.sql(&format!("UPDATE {table} SET v=5"), &[]).unwrap();
    }
    db.sql("VACUUM (INDEX_CLEANUP OFF) deferred", &[]).unwrap();
    db.sql("VACUUM (INDEX_CLEANUP ON) chosen", &[]).unwrap();
    assert_eq!(remaining_index_history(&db, "chosen"), [0, 0]);
    for table in ["deferred", "neighbor"] {
        assert!(
            remaining_index_history(&db, table)
                .iter()
                .all(|&count| count > 0),
            "{table}"
        );
    }
    assert_eq!(reader.sql(indexed, &[]).unwrap().rows, old);
    reader.sql("COMMIT", &[]).unwrap();
    assert_eq!(
        db.sql("SELECT v FROM chosen WHERE v+1=6", &[])
            .unwrap()
            .rows[0]["v"],
        Value::Int(5)
    );
    reader.close().unwrap();
    drop(reader);
    db.close().unwrap();
    drop(db);
    let reopened = provider.open_with_retention(&path, 32 << 20);
    assert!(
        remaining_index_history(&reopened, "chosen")
            .iter()
            .all(|&count| count > 0),
        "the reader's retained index histories become collectible after it closes"
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_publishes_the_scanned_relation_until_completion_or_cancellation(
    #[case] provider: Provider,
    #[values(None, Some(Phase::ScanHeap), Some(Phase::FinalCleanup))] cancel_at: Option<Phase>,
    #[values(64, 171)] budget_kib: i64,
) {
    let directory = tempfile::tempdir().unwrap();
    let worker = Arc::new(provider.open(&directory.path().join("db")));
    worker
        .sql(&format!("SET maintenance_work_mem = '{budget_kib}kB'"), &[])
        .unwrap();
    let allowed_bytes = budget_kib * 1024;
    worker.sql("CREATE TABLE vacuumed(id integer); INSERT INTO vacuumed VALUES (1),(2); ANALYZE vacuumed; INSERT INTO vacuumed VALUES (3)", &[]).unwrap();
    assert_eq!(worker.measured_relation_rows("vacuumed").unwrap(), Some(2));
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
    let (completed, completion) = mpsc::channel();
    let work = std::thread::spawn(move || {
        let result = running.sql("VACUUM vacuumed", &[]);
        completed.send(()).unwrap();
        result
    });
    paused
        .recv_timeout(Duration::from_secs(30))
        .expect("VACUUM to read its second page of document IDs");
    let active = progress().unwrap();
    let rows = clients
        .as_ref()
        .map(|(owner, limited)| (observations(owner, pid), observations(limited, pid)));
    if cancel_at == Some(Phase::ScanHeap) {
        token.cancel();
    }
    // Keep the final phase observable while VACUUM publishes the table's population.
    let publication =
        (cancel_at != Some(Phase::ScanHeap)).then(|| table.statistics_maintenance.read());
    release.send(()).unwrap();
    let mut returned_while_locked = true;
    if let Some(guard) = publication {
        let counts = final_counters(progress);
        if cancel_at == Some(Phase::FinalCleanup) {
            token.cancel();
            returned_while_locked = completion.recv_timeout(Duration::from_secs(10)).is_ok();
        }
        drop(guard);
        assert_eq!(counts, [1, 1, 1, allowed_bytes]);
    }
    let result = work.join().unwrap();
    assert!(
        returned_while_locked,
        "cancelled VACUUM waited for the statistics reader"
    );
    if cancel_at.is_some() {
        assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
        worker.reset_cancellation();
        assert_eq!(worker.measured_relation_rows("vacuumed").unwrap(), Some(2));
    } else {
        result.unwrap();
        assert_eq!(worker.measured_relation_rows("vacuumed").unwrap(), Some(3));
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
    assert_eq!(active.parameters[Parameter::HeapBlocksVacuumed as usize], 0);
    assert_eq!(
        active.parameters[Parameter::MaxDeadTupleBytes as usize],
        allowed_bytes
    );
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
        assert_eq!(visible[0]["heap_blks_vacuumed"], Value::Int(0));
        assert_eq!(
            visible[0]["max_dead_tuple_bytes"],
            Value::Int(allowed_bytes)
        );
        for column in [
            "target",
            "phase",
            "heap_blks_total",
            "heap_blks_scanned",
            "heap_blks_vacuumed",
            "max_dead_tuple_bytes",
        ] {
            assert_eq!(masked[0][column], Value::Null);
        }
        assert!(observations(owner, pid).is_empty());
        assert!(observations(limited, pid).is_empty());
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_physical_heap_scan_keeps_its_generation_while_the_session_writes(#[case] provider: Provider) {
    let root = tempfile::tempdir().unwrap();
    let db = provider.open(&root.path().join("db"));
    db.sql("CREATE TABLE heaps(id integer PRIMARY KEY, val integer); INSERT INTO heaps VALUES(1,10),(2,20),(3,30)", &[]).unwrap();
    let table = db.table("heaps").unwrap().unwrap();
    let generation = table.document_id_namespace();
    let directory = table.tuple_versions.installations().unwrap();
    let reads = db.query_retention_control().unwrap();
    let headers = || {
        let mut rows = Vec::new();
        directory
            .visit_records(generation, &reads, &mut |location, record| {
                rows.push((location, record));
                Ok(true)
            })
            .unwrap();
        rows
    };
    let original = headers();
    assert_eq!(original.len(), 3);
    let mut selected = directory.scan_records(generation, &reads).unwrap();
    let mut observed = Vec::new();
    let mut next = || {
        selected
            .visit_next(
                std::num::NonZeroUsize::MIN,
                &reads,
                &mut |location, record| {
                    observed.push((location, record));
                    Ok(true)
                },
            )
            .unwrap()
    };
    assert!(next());
    db.sql("UPDATE heaps SET val=99 WHERE id=2; DELETE FROM heaps WHERE id=1; INSERT INTO heaps VALUES(4,40)", &[]).unwrap();
    while next() {}
    assert!(!next());
    assert_eq!(observed, original);
    let latest = headers();
    assert_eq!(latest.len(), 5);
    assert_eq!(
        latest
            .iter()
            .filter(|(_, record)| record.mark().is_some())
            .count(),
        2
    );
    let stop = uqa_storage::read_control::StorageReadControl::with_limit(1 << 20);
    let result = directory.visit_records(generation, &stop, &mut |_, _| {
        stop.cancellation().cancel();
        Ok(false)
    });
    assert!(
        matches!(result, Err(uqa_storage::StorageBackendError::Cancelled(_))),
        "{result:?}"
    );
}
