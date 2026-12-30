//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::tests::providers::Provider;
use std::cell::RefCell;
use uqa_core::Value;
use uqa_execution::catalog::activity::BackendActivitySource;
use uqa_sql::SQLParam;

thread_local! {
    static NEXT_BLOCK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

impl Engine {
    pub(crate) fn on_next_vacuum_block(observer: impl FnOnce() + 'static) {
        assert!(NEXT_BLOCK.replace(Some(Box::new(observer))).is_none());
    }
}

pub(super) fn observe_scanned_block() {
    if let Some(observe) = NEXT_BLOCK.take() {
        observe();
    }
}

struct ObservedVacuum<'a, F> {
    publisher: SessionVacuumProgress<'a>,
    sample: F,
}

impl<F: Fn()> ScanProgress for ObservedVacuum<'_, F> {
    fn begin_relation(&self, child: Option<u32>, blocks: i64) {
        self.publisher.begin_relation(child, blocks);
        (self.sample)();
    }

    fn visited_blocks(&self, count: i64) {
        self.publisher.visited_blocks(count);
        (self.sample)();
    }

    fn end_relation(&self, child: Option<u32>, blocks: i64) {
        self.publisher.end_relation(child, blocks);
    }
}

impl<F: Fn()> VacuumProgress for ObservedVacuum<'_, F> {
    fn phase(&self, phase: Phase, indexes: i64) {
        self.publisher.phase(phase, indexes);
        (self.sample)();
    }

    fn index_cleaned(&self) {
        self.publisher.index_cleaned();
        (self.sample)();
    }

    fn dead_items(&self, count: i64, bytes: i64) {
        self.publisher.dead_items(count, bytes);
        (self.sample)();
    }
    fn index_vacuum_finished(&self) {
        self.publisher.index_vacuum_finished();
        (self.sample)();
    }
    fn vacuuming_block(&self, block: u32) {
        self.publisher.vacuuming_block(block);
        (self.sample)();
    }

    fn heap_reclaimed(&self) {
        self.publisher.heap_reclaimed();
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_counts_declared_indexes_through_cleanup_and_cancellation(
    #[case] provider: Provider,
    #[values(None, Some(2), Some(5))] cancel_after: Option<i64>,
) {
    let directory = tempfile::tempdir().unwrap();
    let worker = provider.open(&directory.path().join("db"));
    worker
        .sql(
            "CREATE TABLE vacuum_indexes(k integer PRIMARY KEY, v integer);
        CREATE INDEX another_key ON vacuum_indexes(k);
        CREATE INDEX carried ON vacuum_indexes(k) INCLUDE(v);
        CREATE INDEX expression_key ON vacuum_indexes((v+1));
        CREATE INDEX positive ON vacuum_indexes(v) WHERE v>0;
        CREATE TABLE other_table(k integer PRIMARY KEY);
        INSERT INTO vacuum_indexes VALUES (1,10),(2,20)",
            &[],
        )
        .unwrap();
    let name = worker
        .lookup_visible_table_reference("vacuum_indexes")
        .unwrap()
        .unwrap();
    let table = worker.require_table(&name).unwrap();
    let pid = worker.backend_process_id();
    let declared = worker
        .sql(
            "SELECT count(*) AS n FROM pg_index WHERE indrelid='vacuum_indexes'::regclass",
            &[],
        )
        .unwrap();
    assert_eq!(declared.rows[0]["n"], Value::Int(5));
    let reader = (!matches!(provider, Provider::Memory)).then(|| worker.new_session().unwrap());
    let current = || {
        worker
            .session
            .activity(None, None)
            .unwrap()
            .status
            .command
            .progress
    };
    let reads = StorageReadControl::with_limit(32 << 20);
    let events = RefCell::new(Vec::new());
    let sample = || {
        let report = current().unwrap();
        let [phase, total, done, cycles] = [
            Parameter::Phase,
            Parameter::IndexesTotal,
            Parameter::IndexesProcessed,
            Parameter::IndexVacuumCount,
        ]
        .map(|p| report.parameters[p as usize]);
        if phase == Phase::ScanHeap as i64 {
            return;
        }
        assert_eq!(cycles, 0);
        if let Some(reader) = &reader {
            let projection = reader.sql("SELECT phase,indexes_total,indexes_processed,index_vacuum_count FROM pg_stat_progress_vacuum WHERE pid=$1 AND relid='vacuum_indexes'::regclass",
                &[SQLParam::Scalar(Value::Int(i64::from(pid)))]).unwrap();
            let row = &projection.rows[0];
            let expected_phase = if phase == Phase::CleanUpIndexes as i64 {
                "cleaning up indexes"
            } else {
                "performing final cleanup"
            };
            assert_eq!(row["phase"], Value::Str(expected_phase.into()));
            assert_eq!(row["indexes_total"], Value::Int(total));
            assert_eq!(row["indexes_processed"], Value::Int(done));
            assert_eq!(row["index_vacuum_count"], Value::Int(cycles));
        }
        events.borrow_mut().push((phase, total, done));
        if cancel_after == Some(done) {
            reads.cancellation().cancel();
        }
    };
    let publisher =
        SessionVacuumProgress::begin(&worker.session, table.relation_oids().relation, &reads)
            .unwrap()
            .unwrap();
    let observer = ObservedVacuum { publisher, sample };
    let result =
        worker.collect_vacuum_heap(&name, &table, IndexCleanup::On, Some(&observer), &reads);
    drop(observer);
    assert!(current().is_none());
    let mut expected: Vec<_> = (0..=cancel_after.unwrap_or(5))
        .map(|done| (Phase::CleanUpIndexes as i64, 5, done))
        .collect();
    if cancel_after.is_some() {
        assert!(
            matches!(result, Err(StorageBackendError::Cancelled(_))),
            "{result:?}"
        );
    } else {
        assert_eq!(result.unwrap().rows, 2);
        expected.push((Phase::FinalCleanup as i64, 0, 0));
    }
    assert_eq!(events.into_inner(), expected);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn the_first_heap_pass_reports_an_entirely_deleted_table(#[case] provider: Provider) {
    let root = tempfile::tempdir().unwrap();
    let worker = provider.open(&root.path().join("db"));
    worker
        .sql(
            "BEGIN; CREATE TABLE discarded(n integer); INSERT INTO discarded VALUES(1);
             DELETE FROM discarded; COMMIT;
             BEGIN; INSERT INTO discarded VALUES(2); ROLLBACK",
            &[],
        )
        .unwrap();
    assert!(worker
        .sql("SELECT n FROM discarded", &[])
        .unwrap()
        .rows
        .is_empty());
    let name = worker
        .lookup_visible_table_reference("discarded")
        .unwrap()
        .unwrap();
    let table = worker.require_table(&name).unwrap();
    let reader = (!matches!(provider, Provider::Memory)).then(|| worker.new_session().unwrap());
    let reads = worker.query_retention_control().unwrap();
    let events = RefCell::new(Vec::new());
    let publisher =
        SessionVacuumProgress::begin(&worker.session, table.relation_oids().relation, &reads)
            .unwrap()
            .unwrap();
    let sample = || {
        let report = worker
            .session
            .activity(None, None)
            .unwrap()
            .status
            .command
            .progress
            .unwrap();
        if report.parameters[Parameter::Phase as usize] == Phase::ScanHeap as i64 {
            let counts = [
                Parameter::HeapBlocksTotal,
                Parameter::HeapBlocksScanned,
                Parameter::HeapBlocksVacuumed,
            ]
            .map(|p| report.parameters[p as usize]);
            if let Some(reader) = &reader {
                let query = reader.sql("SELECT phase, heap_blks_total, heap_blks_scanned, heap_blks_vacuumed FROM pg_stat_progress_vacuum WHERE relid='discarded'::regclass AND pid=$1", &[SQLParam::Scalar(Value::Int(i64::from(worker.backend_process_id())))]).unwrap();
                let [row] = &query.rows[..] else {
                    panic!("expected one active VACUUM")
                };
                assert_eq!(row["phase"], Value::Str("scanning heap".into()));
                assert_eq!(
                    ["heap_blks_total", "heap_blks_scanned", "heap_blks_vacuumed"]
                        .map(|column| row[column].clone()),
                    counts.map(Value::Int)
                );
            }
            events.borrow_mut().push(counts);
        }
    };
    let observer = ObservedVacuum { publisher, sample };
    let population = worker
        .collect_vacuum_heap(&name, &table, IndexCleanup::Off, Some(&observer), &reads)
        .unwrap();
    assert_eq!((population.rows, population.pages), (0, 1));
    assert_eq!(events.into_inner(), [[1, 0, 0], [1, 1, 0]]);
}

#[test]
fn a_writer_after_scan_start_cannot_expand_the_captured_heap() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE growing(n int); INSERT INTO growing VALUES (1)",
        &[],
    )
    .unwrap();
    let table = db.require_table("growing").unwrap();
    let reads = StorageReadControl::with_limit(16 << 10);
    let publisher =
        SessionVacuumProgress::begin(&db.session, table.relation_oids().relation, &reads)
            .unwrap()
            .unwrap();
    let inserted = std::cell::Cell::new(false);
    let sample = || {
        if !inserted.replace(true) {
            for id in 2..=1025 {
                db.add_document("growing", id, [("n".into(), Value::Int(2))].into())
                    .unwrap();
            }
        }
    };
    let observer = ObservedVacuum { publisher, sample };
    assert_eq!(
        db.collect_vacuum_heap(
            "public.growing",
            &table,
            IndexCleanup::Off,
            Some(&observer),
            &reads
        )
        .unwrap()
        .rows,
        1
    );
    drop(observer);
    assert!(inserted.get());
    assert_eq!(db.table_doc_ids("growing").unwrap().len(), 1025);
    let directory = table.tuple_versions.installations().unwrap();
    assert!(matches!(
        directory.scan_records(table.document_id_namespace(), &reads),
        Err(StorageBackendError::Memory(_))
    ));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_vacuum_releases_dead_pointers_only_after_every_index_finishes(#[case] provider: Provider) {
    use uqa_storage::mvcc::TupleVersionRecord;

    let root = tempfile::tempdir().unwrap();
    let worker = provider.open(&root.path().join("db"));
    worker.sql("CREATE TABLE vacuum_pointers(k int PRIMARY KEY, v int); CREATE INDEX vacuum_values ON vacuum_pointers(v)", &[]).unwrap();
    worker
        .sql(
            "BEGIN; INSERT INTO vacuum_pointers VALUES (1,10),(2,20)",
            &[],
        )
        .unwrap();
    let name = worker
        .lookup_visible_table_reference("vacuum_pointers")
        .unwrap()
        .unwrap();
    let table = worker.require_table(&name).unwrap();
    let slots = [1, 2].map(|id| {
        worker
            .get_query_document_metadata(&name, id)
            .unwrap()
            .unwrap()
            .tuple_location()
            .unwrap()
    });
    worker
        .sql("ROLLBACK; INSERT INTO vacuum_pointers VALUES (3,30)", &[])
        .unwrap();
    let reads = StorageReadControl::with_limit(4 << 20);
    let marks = worker
        .storage
        .tuple_mark_writer(&table.tuple_versions)
        .unwrap();
    let namespace = table.document_id_namespace();
    let read = |location| marks.read_record(namespace, location, &reads).unwrap();
    worker
        .sql("VACUUM (INDEX_CLEANUP OFF) vacuum_pointers", &[])
        .unwrap();
    assert_eq!(slots.map(read), [Some(TupleVersionRecord::Dead); 2]);
    let reader = (!matches!(provider, Provider::Memory)).then(|| worker.new_session().unwrap());
    for cancel in [true, false] {
        let control = StorageReadControl::with_limit(4 << 20);
        let events = RefCell::new(Vec::new());
        let publisher =
            SessionVacuumProgress::begin(&worker.session, table.relation_oids().relation, &control)
                .unwrap()
                .unwrap();
        let observer = ObservedVacuum {
            publisher,
            sample: || {
                let report = worker
                    .session
                    .activity(None, None)
                    .unwrap()
                    .status
                    .command
                    .progress
                    .unwrap();
                let [phase, dead, bytes, total, done, cycles] = [
                    Parameter::Phase,
                    Parameter::DeadItemIDs,
                    Parameter::DeadTupleBytes,
                    Parameter::IndexesTotal,
                    Parameter::IndexesProcessed,
                    Parameter::IndexVacuumCount,
                ]
                .map(|field| report.parameters[field as usize]);
                if phase == Phase::VacuumIndexes as i64 || phase == Phase::VacuumHeap as i64 {
                    assert_eq!(dead, 2);
                    assert!(
                        bytes
                            >= 2 * i64::try_from(size_of::<uqa_storage::TupleLocation>()).unwrap()
                    );
                    if let Some(reader) = &reader {
                        let observed = reader.sql("SELECT num_dead_item_ids, dead_tuple_bytes, index_vacuum_count FROM pg_stat_progress_vacuum WHERE pid=$1", &[SQLParam::Scalar(Value::Int(i64::from(worker.backend_process_id())))]).unwrap();
                        assert_eq!(observed.rows[0]["num_dead_item_ids"], Value::Int(dead));
                        assert_eq!(observed.rows[0]["dead_tuple_bytes"], Value::Int(bytes));
                        assert_eq!(observed.rows[0]["index_vacuum_count"], Value::Int(cycles));
                    }
                    if cancel && phase == Phase::VacuumIndexes as i64 && done == 1 {
                        control.cancellation().cancel();
                    }
                }
                events.borrow_mut().push((phase, total, done, cycles));
            },
        };
        let run =
            worker.collect_vacuum_heap(&name, &table, IndexCleanup::On, Some(&observer), &control);
        drop(observer);
        let events = events.into_inner();
        assert!(events.contains(&(Phase::VacuumIndexes as i64, 2, 1, 0)));
        if cancel {
            assert!(run.is_err());
            assert_eq!(slots.map(read), [Some(TupleVersionRecord::Dead); 2]);
            assert!(events
                .iter()
                .all(|&(phase, _, _, _)| phase != Phase::VacuumHeap as i64));
        } else {
            assert_eq!(run.unwrap().rows, 1);
            assert!(events.contains(&(Phase::VacuumIndexes as i64, 2, 2, 0)));
            assert!(events.contains(&(Phase::VacuumHeap as i64, 0, 0, 1)));
            assert_eq!(slots.map(read), [None; 2]);
        }
    }
    assert_eq!(
        worker
            .sql("SELECT k FROM vacuum_pointers WHERE v=30", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(3))
    );
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_protects_released_savepoints_and_reads_the_current_committed_rows(
    #[case] provider: Provider,
) {
    let root = tempfile::tempdir().unwrap();
    let worker = provider.open(&root.path().join("db"));
    worker
        .sql("CREATE TABLE moving(id int PRIMARY KEY)", &[])
        .unwrap();
    let writer = worker.new_session().unwrap();
    worker
        .sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT * FROM moving",
            &[],
        )
        .unwrap();
    writer
        .sql(
            "BEGIN; SAVEPOINT changes; INSERT INTO moving VALUES(41); RELEASE changes",
            &[],
        )
        .unwrap();
    let name = worker
        .lookup_visible_table_reference("moving")
        .unwrap()
        .unwrap();
    let table = worker.require_table(&name).unwrap();
    let location = writer
        .get_query_document_metadata(&name, 41)
        .unwrap()
        .unwrap()
        .tuple_location()
        .unwrap();
    let control = StorageReadControl::with_limit(4 << 20);
    let marks = worker
        .storage
        .tuple_mark_writer(&table.tuple_versions)
        .unwrap();
    let read = || {
        marks
            .read_record(table.document_id_namespace(), location, &control)
            .unwrap()
    };
    let header = read().unwrap();
    let committed = std::cell::Cell::new(false);
    let observer = ObservedVacuum {
        publisher: SessionVacuumProgress::begin(
            &worker.session,
            table.relation_oids().relation,
            &control,
        )
        .unwrap()
        .unwrap(),
        sample: || {
            if !committed.replace(true) {
                writer.sql("COMMIT", &[]).unwrap();
            }
        },
    };
    let first = worker
        .collect_vacuum_heap(&name, &table, IndexCleanup::On, Some(&observer), &control)
        .unwrap();
    drop(observer);
    assert!(committed.get());
    assert_eq!(first.rows, 0);
    assert_eq!(read(), Some(header));
    assert!(worker
        .sql("SELECT id FROM moving", &[])
        .unwrap()
        .rows
        .is_empty());
    let second = worker
        .collect_vacuum_heap(&name, &table, IndexCleanup::On, None, &control)
        .unwrap();
    assert_eq!(second.rows, 1);
    assert_eq!(read(), Some(header));
    worker.sql("COMMIT", &[]).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_defers_committed_deletes_until_the_last_old_snapshot_is_released(
    #[case] provider: Provider,
    #[values(false, true)] cursor: bool,
) {
    use uqa_storage::mvcc::TupleVersionRecord;
    let dir = tempfile::tempdir().unwrap();
    let worker = provider.open(&dir.path().join("db"));
    worker.sql("CREATE TABLE pinned_heap(id int PRIMARY KEY); INSERT INTO pinned_heap VALUES (11),(22)", &[]).unwrap();
    let name = worker
        .lookup_visible_table_reference("pinned_heap")
        .unwrap()
        .unwrap();
    let table = worker.require_table(&name).unwrap();
    let slot = worker
        .get_query_document_metadata(&name, 11)
        .unwrap()
        .unwrap()
        .tuple_location()
        .unwrap();
    let snapshot = worker.new_session().unwrap();
    snapshot.sql("SET track_activities=off", &[]).unwrap();
    let select = "SELECT id FROM pinned_heap WHERE id=11";
    if cursor {
        snapshot
            .sql(
                "BEGIN; DECLARE old_row CURSOR FOR SELECT id FROM pinned_heap WHERE id=11",
                &[],
            )
            .unwrap();
    } else {
        snapshot
            .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
            .unwrap();
        snapshot.sql(select, &[]).unwrap();
    }
    worker
        .sql("DELETE FROM pinned_heap WHERE id=11", &[])
        .unwrap();
    let reads = StorageReadControl::with_limit(4 << 20);
    let marks = worker
        .storage
        .tuple_mark_writer(&table.tuple_versions)
        .unwrap();
    let read = || {
        marks
            .read_record(table.document_id_namespace(), slot, &reads)
            .unwrap()
    };
    let header = read().unwrap();
    assert!(header.mark().is_some());
    worker
        .sql("VACUUM (INDEX_CLEANUP ON) pinned_heap", &[])
        .unwrap();
    assert_eq!(read(), Some(header));
    assert_eq!(
        snapshot
            .sql(
                if cursor {
                    "FETCH NEXT FROM old_row"
                } else {
                    select
                },
                &[]
            )
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(11))
    );
    snapshot
        .sql(if cursor { "CLOSE old_row" } else { "COMMIT" }, &[])
        .unwrap();
    worker
        .sql("VACUUM (INDEX_CLEANUP OFF) pinned_heap", &[])
        .unwrap();
    assert_eq!(read(), Some(TupleVersionRecord::Dead));
    worker
        .sql("VACUUM (INDEX_CLEANUP ON) pinned_heap", &[])
        .unwrap();
    assert_eq!(read(), None);
    if cursor {
        snapshot.sql("COMMIT", &[]).unwrap();
    }
    assert_eq!(
        worker
            .sql("SELECT id FROM pinned_heap", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(22))
    );
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn heap_rewrite_keeps_rows_visible_to_a_snapshot_taken_on_another_table(
    #[case] provider: Provider,
    #[values(
        "VACUUM FULL source_rows",
        "CLUSTER source_rows USING source_rows_pkey"
    )]
    rewrite: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let worker = provider.open(&dir.path().join("db"));
    worker.sql("CREATE TABLE source_rows(id int PRIMARY KEY); INSERT INTO source_rows VALUES (1),(2),(3); CREATE TABLE anchor(id int); INSERT INTO anchor VALUES (1)", &[]).unwrap();
    let previous = worker.new_session().unwrap();
    previous
        .sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT id FROM anchor",
            &[],
        )
        .unwrap();
    worker
        .sql("DELETE FROM source_rows WHERE id <= 2", &[])
        .unwrap();
    worker.sql(rewrite, &[]).unwrap();
    let count = "SELECT count(*) FROM source_rows";
    assert_eq!(
        worker.sql(count, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(1))
    );
    assert_eq!(
        previous.sql(count, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(3))
    );
    previous.sql("COMMIT", &[]).unwrap();
    worker.sql(rewrite, &[]).unwrap();
    assert_eq!(
        previous.sql(count, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(1))
    );
    let observer = worker.new_session().unwrap();
    observer
        .sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT id FROM anchor",
            &[],
        )
        .unwrap();
    worker.sql(rewrite, &[]).unwrap();
    worker.sql(rewrite, &[]).unwrap();
    assert_eq!(
        observer.sql(count, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(1))
    );
    observer.sql("COMMIT", &[]).unwrap();
    previous
        .sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT id FROM anchor",
            &[],
        )
        .unwrap();
    worker
        .sql(
            "TRUNCATE source_rows; INSERT INTO source_rows VALUES (4)",
            &[],
        )
        .unwrap();
    worker.sql(rewrite, &[]).unwrap();
    assert_eq!(
        previous.sql(count, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(0))
    );
    previous.sql("COMMIT", &[]).unwrap();
    assert_eq!(
        previous
            .sql("SELECT id FROM source_rows", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(4))
    );
}
