//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_sql::semantics::parameters::statistics::StatisticsFetch;

#[test]
fn maintenance_rounds_and_caps_each_report_before_adding_it() {
    use std::time::Duration;
    let mut usage = MaintenanceUsage::default();
    for (now, micros, total) in [
        (1, 0, 0),
        (2, 400, 1),
        (3, 400, 2),
        (4, 1000, 3),
        (5, 1001, 5),
    ] {
        usage.record(now, Duration::from_micros(micros));
        assert_eq!(usage.elapsed_ms, total);
        assert_eq!(usage.count, now);
        assert_eq!(usage.last, Some(now));
    }
    usage.record(6, Duration::MAX);
    assert_eq!(usage.elapsed_ms, 5 + i64::from(i32::MAX));
}

#[test]
fn aborted_changes_count_attempts_without_adding_live_rows() {
    let database = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let view = session.view(&database, StatisticsFetch::None);
    let mut writes = RelationWrites::default();
    let oid = 42;
    for change in [
        HeapChange::Insert,
        HeapChange::Insert,
        HeapChange::Insert,
        HeapChange::Update(UpdatePlacement::Indexed),
        HeapChange::Delete,
    ] {
        writes.record(oid, [1; 16], change);
    }
    let attempts = TupleCounts {
        inserted: 3,
        updated: 1,
        deleted: 1,
        ..TupleCounts::default()
    };
    assert_eq!(view.pending_tuples(oid, writes.current(oid)), attempts);
    assert_eq!(view.relation(oid), RelationUsage::default());
    writes.abort(&session, &database);
    assert_eq!(view.pending_tuples(oid, TupleCounts::default()), attempts);
    session.disconnect(&database);
    assert_eq!(
        view.relation(oid),
        RelationUsage {
            tuples: attempts,
            live: 0,
            dead: 4,
            modified: 0,
            inserted_since_vacuum: 3,
            ..RelationUsage::default()
        }
    );
    let mut parent = RelationWrites::default();
    parent.record(oid, [1; 16], HeapChange::Insert);
    parent.record(oid, [1; 16], HeapChange::Insert);
    let mut child = RelationWrites::default();
    child.record(oid, [1; 16], HeapChange::Insert);
    child.record(oid, [1; 16], HeapChange::Update(UpdatePlacement::Indexed));
    child.record(oid, [1; 16], HeapChange::Delete);
    child.abort(&session, &database);
    assert_eq!(view.pending_tuples(oid, parent.current(oid)), attempts);
    parent.commit(&session, &database);
    session.disconnect(&database);
    assert_eq!(
        view.relation(oid),
        RelationUsage {
            tuples: TupleCounts {
                inserted: 6,
                updated: 2,
                deleted: 2,
                ..TupleCounts::default()
            },
            live: 2,
            dead: 6,
            modified: 2,
            inserted_since_vacuum: 6,
            ..RelationUsage::default()
        }
    );
}

#[test]
fn truncation_uses_the_first_saved_counts_on_abort_and_the_last_heap_on_commit() {
    let database = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let view = session.view(&database, StatisticsFetch::None);
    let oid = 61;
    let mut seed = RelationWrites::default();
    seed.record(oid, [1; 16], HeapChange::Insert);
    seed.record(oid, [1; 16], HeapChange::Insert);
    seed.commit(&session, &database);
    session.disconnect(&database);
    let mut outer = RelationWrites::default();
    outer.record(oid, [1; 16], HeapChange::Update(UpdatePlacement::Indexed));
    outer.record(oid, [1; 16], HeapChange::Truncate);
    outer.record(oid, [1; 16], HeapChange::Insert);
    let mut child = RelationWrites::default();
    child.record(oid, [1; 16], HeapChange::Truncate);
    child.record(oid, [1; 16], HeapChange::Delete);
    outer.release(child);
    assert_eq!(
        outer.current(oid),
        TupleCounts {
            deleted: 1,
            ..TupleCounts::default()
        }
    );
    outer.abort(&session, &database);
    session.disconnect(&database);
    assert_eq!(
        view.relation(oid),
        RelationUsage {
            tuples: TupleCounts {
                inserted: 2,
                updated: 1,
                deleted: 0,
                ..TupleCounts::default()
            },
            live: 2,
            dead: 1,
            modified: 2,
            inserted_since_vacuum: 2,
            ..RelationUsage::default()
        }
    );
    let mut committed = RelationWrites::default();
    committed.record(oid, [1; 16], HeapChange::Delete);
    committed.record(oid, [1; 16], HeapChange::Truncate);
    committed.record(oid, [1; 16], HeapChange::Insert);
    committed.commit(&session, &database);
    session.disconnect(&database);
    assert_eq!(
        view.relation(oid),
        RelationUsage {
            tuples: TupleCounts {
                inserted: 3,
                updated: 1,
                deleted: 0,
                ..TupleCounts::default()
            },
            live: 1,
            dead: 0,
            modified: 3,
            inserted_since_vacuum: 1,
            ..RelationUsage::default()
        }
    );
}

#[test]
fn function_and_relation_reads_share_one_snapshot() {
    let database = DatabaseStatistics::default();
    let writer = SessionStatistics::default();
    let observer = SessionStatistics::default();
    let view = observer.view(&database, StatisticsFetch::Snapshot);
    let oid = 87;
    assert!(view.function(33).is_none());
    let mut transaction = RelationWrites::default();
    transaction.record(oid, [1; 16], HeapChange::Insert);
    transaction.commit(&writer, &database);
    writer.disconnect(&database);
    assert_eq!(view.relation(oid).live, 0);
    view.clear_snapshot();
    assert_eq!(view.relation(oid).live, 1);
    view.reset_relation(oid);
    assert_eq!(view.relation(oid).live, 1);
    view.clear_snapshot();
    assert_eq!(view.relation(oid).live, 0);
}

#[test]
fn dropping_a_relation_discards_late_reports_from_its_previous_owner() {
    let database = DatabaseStatistics::default();
    let writer = SessionStatistics::default();
    let remover = SessionStatistics::default();
    let oid = 131;
    let mut old = RelationWrites::default();
    old.record(oid, [1; 16], HeapChange::Insert);
    old.commit(&writer, &database);

    let mut removal = RelationWrites::default();
    removal.record(oid, [1; 16], HeapChange::Drop);
    removal.commit(&remover, &database);
    let before = writer.view(&database, StatisticsFetch::None);
    assert_eq!(
        before.pending_tuples(oid, TupleCounts::default()).inserted,
        1
    );
    assert_eq!(before.relation(oid), RelationUsage::default());

    let mut next = RelationWrites::default();
    next.record(oid, [2; 16], HeapChange::Create);
    next.record(oid, [2; 16], HeapChange::Insert);
    next.commit(&remover, &database);
    writer.disconnect(&database);
    assert_eq!(
        before.pending_tuples(oid, TupleCounts::default()).inserted,
        0
    );
    assert_eq!(before.relation(oid), RelationUsage::default());
    remover.disconnect(&database);
    assert_eq!(before.relation(oid).live, 1);
}

#[test]
fn a_rolled_back_creation_does_not_publish_dead_rows() {
    let database = DatabaseStatistics::default();
    let writer = SessionStatistics::default();
    let oid = 54;
    let mut created = RelationWrites::default();
    created.record(oid, [2; 16], HeapChange::Create);
    created.record(oid, [2; 16], HeapChange::Insert);
    created.abort(&writer, &database);
    writer.disconnect(&database);
    assert!(!database.relations.lock().contains_key(&oid));
}

#[test]
fn physical_placements_survive_nested_truncation_regardless_of_the_outcome() {
    use uqa_storage::DocumentMetadata;
    let oid = 104;
    let version = |block, offset| {
        DocumentMetadata::with_tuple_xmin(2)
            .with_tuple_location(uqa_core::TupleLocation::new(block, offset).unwrap())
    };
    let placement =
        UpdatePlacement::between(version(1, 3), version(2, 3), || panic!("different blocks"))
            .unwrap();
    assert_eq!(placement, UpdatePlacement::NewPage);
    let same = UpdatePlacement::between(version(1, 3), version(1, 4), || Ok(true)).unwrap();
    assert_eq!(same, UpdatePlacement::HeapOnly);
    for committed in [false, true] {
        let database = DatabaseStatistics::default();
        let session = SessionStatistics::default();
        let mut root = RelationWrites::default();
        root.record(oid, [2; 16], HeapChange::Update(placement));
        let mut child = RelationWrites::default();
        child.record(oid, [2; 16], HeapChange::Update(same));
        child.record(oid, [2; 16], HeapChange::Truncate);
        child.record(oid, [2; 16], HeapChange::Truncate);
        root.release(child);
        let mut expected = TupleCounts {
            heap_only: 1,
            new_page: 1,
            ..TupleCounts::default()
        };
        assert_eq!(root.current(oid), expected);
        if committed {
            root.commit(&session, &database);
        } else {
            root.abort(&session, &database);
            expected.updated = 1;
        }
        session.disconnect(&database);
        assert_eq!(database.relations.lock()[&oid].usage.tuples, expected);
    }
}

#[test]
fn an_analyze_estimate_depends_on_when_the_session_flushes_its_committed_tuples() {
    use std::time::Instant;
    let oid = 42;
    let identity = [1; 16];
    for analyze_first in [false, true] {
        let database = DatabaseStatistics::default();
        let writer = SessionStatistics::default();
        let worker = SessionStatistics::default();
        let mut writes = RelationWrites::default();
        for _ in 0..2 {
            writes.record(oid, identity, HeapChange::Insert);
        }
        writes.commit(&writer, &database);
        let sample = || {
            worker.report_maintenance(
                &database,
                oid,
                identity,
                MaintenanceReport::new(Instant::now(), MaintenanceAction::AutomaticAnalyze, 2, 0)
                    .unwrap(),
                TupleCounts::default(),
            );
        };
        // PostgreSQL replaces the estimate at ANALYZE. A later flush adds
        // the pending delta even when the sample already included those rows.
        if analyze_first {
            sample();
        }
        writer.disconnect(&database);
        if !analyze_first {
            sample();
        }
        let result = worker.view(&database, StatisticsFetch::None).relation(oid);
        assert_eq!(result.tuples.inserted, 2);
        assert_eq!(result.live, if analyze_first { 4 } else { 2 });
        assert_eq!(result.autoanalyze.count, 1);
    }
}
