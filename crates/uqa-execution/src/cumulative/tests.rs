//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_sql::routines::{RoutineBody, SQLUserFunction};

fn function(oid: u32, identity: FunctionID) -> SQLUserFunction {
    let uqa_sql::Statement::CreateFunction(mut def) = uqa_sql::compile(
        "CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS $$BEGIN RETURN 1; END$$",
    )
    .unwrap()
    .remove(0) else {
        unreachable!()
    };
    def.object_id = Some(identity);
    def.catalog_oid = Some(oid);
    SQLUserFunction::new(*def, RoutineBody::Source)
}

fn commit(session: &SessionStatistics, db: &DatabaseStatistics) {
    let registry = uqa_sql::routines::registry::RoutineRegistry::new();
    session.finish_transaction(
        db,
        database::TransactionOutcome::Commit,
        || &registry,
        Default::default,
    );
}

#[test]
fn subscription_reconciliation_excludes_worker_admission_from_snapshot_to_retirement() {
    use super::subscriptions::{SubscriptionProgress, SubscriptionWorkerKind};
    use std::num::NonZeroU32;

    let db = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let subscription = NonZeroU32::MIN;
    let register = || db.register_worker(subscription, 1, SubscriptionWorkerKind::Apply);
    let previous = register().unwrap();
    let routines = uqa_sql::routines::registry::RoutineRegistry::new();
    session
        .view(&db, StatisticsFetch::None)
        .subscription_changed(subscription.get());
    session.finish_transaction(
        &db,
        database::TransactionOutcome::Commit,
        || &routines,
        || {
            // A concurrent admission must wait even if it sees a newer definition.
            assert!(db.subscriptions.try_lock().is_none());
            uqa_sql::catalog::subscriptions::Subscriptions::new()
        },
    );
    assert!(previous.progress(SubscriptionProgress::default()).is_err());
    let next = register().unwrap();
    drop(previous);
    next.progress(SubscriptionProgress::default()).unwrap();
}

#[test]
fn publication_interval_and_requested_report_share_pending_counters() {
    let db = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let view = session.view(&db, StatisticsFetch::None);
    let routine = function(73, [8; 16]);
    let start = Instant::now();
    view.catalog_scan();
    session.report(&db, start, false);
    let call = || {
        view.invoke(FunctionTracking::Procedural, &routine, || Ok(()))
            .unwrap();
    };
    call();
    session.report(&db, start + REPORT_INTERVAL / 2, false);
    assert_eq!(view.function(73).unwrap().calls, 0);
    assert_eq!(view.pending_function(73).unwrap().calls, 1);
    session.report(&db, start + REPORT_INTERVAL, false);
    assert_eq!(view.function(73).unwrap().calls, 1);
    assert!(view.pending_function(73).is_none());
    call();
    view.force_next_flush();
    assert_eq!(view.function(73).unwrap().calls, 1);
    session.report(&db, start + REPORT_INTERVAL, false);
    assert_eq!(view.function(73).unwrap().calls, 2);
    call();
    session.report(&db, start + REPORT_INTERVAL, false);
    assert_eq!(view.pending_function(73).unwrap().calls, 1);
    session.disconnect(&db);
    assert_eq!(view.function(73).unwrap().calls, 3);
}

#[test]
fn empty_reports_consume_the_force_request_without_starting_a_new_interval() {
    let db = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let view = session.view(&db, StatisticsFetch::None);
    let routine = function(73, [8; 16]);
    let call = || {
        view.invoke(FunctionTracking::Procedural, &routine, || Ok(()))
            .unwrap();
    };
    let start = Instant::now();
    session.report(&db, start, false);
    call();
    session.report(&db, start, false);
    assert_eq!(view.function(73).unwrap().calls, 1);
    view.force_next_flush();
    session.report(&db, start + REPORT_INTERVAL / 2, false);
    call();
    session.report(&db, start + REPORT_INTERVAL / 2, false);
    assert_eq!(view.function(73).unwrap().calls, 1);
    assert_eq!(view.pending_function(73).unwrap().calls, 1);
    session.report(&db, start + REPORT_INTERVAL, false);
    assert_eq!(view.function(73).unwrap().calls, 2);
}

#[test]
fn recursion_charges_each_interval_once_and_counts_successful_returns_only() {
    let db = DatabaseStatistics::default();
    let session = SessionStatistics::default();
    let view = session.view(&db, StatisticsFetch::None);
    let outer = function(73, [8; 16]);
    let nested = function(74, [9; 16]);
    let mode = FunctionTracking::All;
    view.invoke(mode, &outer, || {
        view.invoke(mode, &outer, || view.invoke(mode, &nested, || Ok(())))
    })
    .unwrap();
    let recursive = view.pending_function(73).unwrap();
    let inner = view.pending_function(74).unwrap();
    assert_eq!(inner.total, inner.own);
    assert_eq!(recursive.calls, 2);
    assert_eq!(recursive.total, recursive.own + inner.total);
    let error = view.invoke(mode, &outer, || {
        view.invoke(mode, &nested, || Ok(()))?;
        Err::<(), _>(uqa_sql::SQLError::Internal("outer failure".into()))
    });
    assert!(error.is_err());
    assert_eq!(view.pending_function(73), Some(recursive));
    assert_eq!(view.pending_function(74).unwrap().calls, 2);
}

#[test]
fn retiring_an_identity_discards_reports_for_an_earlier_occupant_of_its_oid() {
    let db = DatabaseStatistics::default();
    let writer = SessionStatistics::default();
    let remover = SessionStatistics::default();
    let before = writer.view(&db, StatisticsFetch::None);
    before
        .invoke(FunctionTracking::All, &function(71, [3; 16]), || Ok(()))
        .unwrap();
    remover.routine_changed([3; 16]);
    commit(&remover, &db);
    let after = remover.view(&db, StatisticsFetch::None);
    assert!(after.function(71).is_none());
    after
        .invoke(FunctionTracking::All, &function(71, [4; 16]), || Ok(()))
        .unwrap();
    writer.disconnect(&db);
    assert_eq!(after.function(71).unwrap().calls, 0);
    remover.disconnect(&db);
    assert_eq!(after.function(71).unwrap().calls, 1);
}

#[test]
fn a_delayed_report_keeps_the_last_transaction_stop() {
    use super::access::ScanSource;
    use uqa_core::catalog_identity::CatalogObjectIdentity;
    let db = DatabaseStatistics::default();
    let owner = CatalogObjectIdentity {
        oid: 71,
        object_id: [3; 16],
    };
    for disconnect in [false, true] {
        let session = SessionStatistics::default();
        let view = session.view(&db, StatisticsFetch::None);
        let start = Instant::now();
        view.catalog_scan();
        session.report(&db, start, false);
        let mut scan = session.relation_scan(&db, owner, ScanSource::Heap).unwrap();
        scan.begin();
        commit(&session, &db);
        let stop = session.pending.lock().last_stop.expect("transaction stop");
        session.report(&db, start + REPORT_INTERVAL / 2, false);
        assert_eq!(view.pending_access(71).scans, 1);
        if disconnect {
            session.disconnect(&db);
        } else {
            session.report(&db, start + REPORT_INTERVAL, false);
        }
        assert_eq!(view.relation(71).last_scan, Some(stop));
        assert_eq!(view.pending_access(71).scans, 0);
    }
}

#[test]
fn an_interrupted_page_reports_the_prefix_up_to_the_error() {
    use super::access::ScanSource;
    use uqa_core::catalog_identity::CatalogObjectIdentity;
    let session = SessionStatistics::default();
    let db = DatabaseStatistics::default();
    let owner = CatalogObjectIdentity {
        oid: 72,
        object_id: [4; 16],
    };
    let mut scan = session
        .relation_scan(&db, owner, ScanSource::index(owner))
        .unwrap();
    scan.begin();
    let visit = || {
        let mut page = scan.page();
        for item in [Ok(()), Err("stop"), Ok(())] {
            page.visit();
            item?;
        }
        Ok(())
    };
    assert_eq!(visit(), Err("stop"));
    let access = session.view(&db, StatisticsFetch::None).pending_access(72);
    assert_eq!((access.scans, access.returned, access.fetched), (1, 2, 2));
}

#[test]
fn implicit_scans_finish_at_idle_or_disconnect_even_after_a_previous_stop() {
    use super::access::ScanSource;
    use uqa_core::catalog_identity::CatalogObjectIdentity;

    let owner = CatalogObjectIdentity {
        oid: 73,
        object_id: [6; 16],
    };
    for disconnect in [false, true] {
        for earlier in [false, true] {
            let db = DatabaseStatistics::default();
            let session = SessionStatistics::default();
            let view = session.view(&db, StatisticsFetch::None);
            let start = Instant::now();
            view.catalog_scan();
            session.report(&db, start, false);
            if earlier {
                session
                    .relation_scan(&db, owner, ScanSource::Heap)
                    .unwrap()
                    .begin();
                commit(&session, &db);
                // Simulate a transaction that finished a full reporting interval earlier.
                let previous = uqa_core::clock_timestamp_micros()
                    - i64::try_from(REPORT_INTERVAL.as_micros()).unwrap();
                session.pending.lock().last_stop = Some(previous);
            }
            let before = uqa_core::clock_timestamp_micros();
            session
                .relation_scan(&db, owner, ScanSource::Heap)
                .unwrap()
                .begin();
            if disconnect {
                session.disconnect(&db);
                assert!(view.relation(73).last_scan.is_some_and(|t| t >= before));
            } else {
                session.report(&db, start + REPORT_INTERVAL / 2, false);
                let stop = session
                    .pending
                    .lock()
                    .last_stop
                    .expect("implicit stop at idle");
                assert!(stop >= before);
                session.report(&db, start + REPORT_INTERVAL, false);
                assert_eq!(view.relation(73).last_scan, Some(stop));
            }
        }
    }
}

#[test]
fn snapshots_resolve_live_backend_identities_before_reading_counters() {
    use crate::catalog::activity::BackendType;
    use uqa_core::io_usage::WALUsage;
    let database = DatabaseStatistics::default();
    let first = SessionStatistics::default();
    let second = SessionStatistics::default();
    let observer = SessionStatistics::default();
    let view = observer.view(&database, StatisticsFetch::Snapshot);
    let pid = 173;
    assert!(view.backend(pid).is_none());
    assert_eq!(view.snapshot_timestamp(), None);
    first.backend_connected(&database, pid, 1, BackendType::Client);
    let delta = WALUsage {
        records: 3,
        bytes: 121,
        full_page_images: 1,
        buffers_full: 2,
    };
    first.wal(delta);
    first.report(&database, Instant::now(), false);
    assert_eq!(view.backend(pid).unwrap().wal, delta);
    assert_eq!(view.wal().counts, delta);
    view.reset_backend(pid);
    assert_eq!(view.backend(pid).unwrap().wal, delta);
    view.clear_snapshot();
    assert_eq!(view.backend(pid).unwrap().wal, WALUsage::default());
    assert!(view.backend(pid).unwrap().reset.is_some());
    assert_eq!(view.wal().counts, delta);
    first.disconnect(&database);
    assert!(view.backend(pid).is_none());
    second.backend_connected(&database, pid, 2, BackendType::AutovacuumWorker);
    assert!(view.backend(pid).is_none());
    view.clear_snapshot();
    let active = view.backend(pid).unwrap();
    assert_eq!(active.kind, BackendType::AutovacuumWorker);
    assert_eq!(active.reset, None);
    second.wal(delta);
    view.reset_shared(Some(server::ResetTarget::WAL));
    assert_eq!(view.wal().counts, delta);
    view.clear_snapshot();
    assert_eq!(view.wal().counts, WALUsage::default());
    second.disconnect(&database);
    view.clear_snapshot();
    assert!(view.backend(pid).is_none());
    assert_eq!(view.wal().counts, delta);
}
