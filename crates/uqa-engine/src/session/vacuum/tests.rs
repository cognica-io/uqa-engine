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

struct ObservedCleanup<'a, F> {
    publisher: SessionVacuumProgress<'a>,
    sample: F,
}

impl<F> ScanProgress for ObservedCleanup<'_, F> {
    fn begin_relation(&self, child: Option<u32>, blocks: i64) {
        self.publisher.begin_relation(child, blocks);
    }

    fn visited_blocks(&self, count: i64) {
        self.publisher.visited_blocks(count);
    }

    fn end_relation(&self, child: Option<u32>, blocks: i64) {
        self.publisher.end_relation(child, blocks);
    }
}

impl<F: Fn()> VacuumProgress for ObservedCleanup<'_, F> {
    fn phase(&self, phase: Phase, indexes: i64) {
        self.publisher.phase(phase, indexes);
        (self.sample)();
    }

    fn index_cleaned(&self) {
        self.publisher.index_cleaned();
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
    let progress = worker
        .session
        .begin_progress(CommandProgress::new(
            ProgressCommand::Vacuum,
            table.relation_oids().relation,
        ))
        .unwrap();
    let observer = ObservedCleanup {
        publisher: SessionVacuumProgress(progress),
        sample,
    };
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
        assert_eq!(result.unwrap(), 2);
        expected.push((Phase::FinalCleanup as i64, 0, 0));
    }
    assert_eq!(events.into_inner(), expected);
}
