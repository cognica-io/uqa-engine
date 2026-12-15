//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exercise publisher discovery with the same catalog used by SQL clients.

use super::providers::Provider;
use crate::{
    Engine, PublisherOperation, SubscriptionPublisher, SubscriptionTables, TableSyncProgress,
};
use std::{num::NonZeroU32, sync::Arc};
use uqa_core::{memory::ProductionControl, LogSequenceNumber, RelationIdentity, Value};
use uqa_sql::{catalog::subscriptions::StoredSubscription, SQLError};

struct Publisher(Vec<(String, RelationIdentity)>);

impl SubscriptionPublisher for Publisher {
    fn tables(
        &self,
        row: &StoredSubscription,
        visit: &mut dyn SubscriptionTables,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        for (publication, table) in &self.0 {
            control.check()?;
            if row.publications.contains(publication) {
                visit(table)?;
            }
        }
        Ok(())
    }

    fn apply(
        &self,
        _row: &StoredSubscription,
        _operation: PublisherOperation,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        Ok(())
    }
}

pub(crate) fn attach_publisher(subscriber: &Engine) {
    let publisher = Engine::new();
    publisher
        .sql(
            "CREATE SCHEMA transfer;
        CREATE TABLE transfer.prices (id integer primary key, total integer);
        CREATE TABLE transfer.orders (id integer primary key, price integer);
        CREATE TABLE transfer.orders_archive (id integer primary key, price integer);
        CREATE TABLE transfer.missing (id integer);
        CREATE PUBLICATION sales FOR TABLE transfer.prices, transfer.orders;
        CREATE PUBLICATION archive FOR TABLE transfer.orders, transfer.orders_archive;
        CREATE PUBLICATION absent FOR TABLE transfer.missing;
        CREATE PUBLICATION nothing_yet;",
            &[],
        )
        .unwrap();
    let mapping = publisher.sql(
        "SELECT pubname, schemaname, tablename FROM pg_catalog.pg_publication_tables ORDER BY pubname, schemaname, tablename",
        &[],
    ).unwrap().rows.into_iter().map(|row| {
        let text = |key: &str| match &row[key] {
            Value::Str(s) => s.clone(),
            value => panic!("{key} is {value:?}"),
        };
        (text("pubname"), RelationIdentity::new(text("schemaname"), text("tablename")))
    }).collect::<Vec<_>>();
    assert_eq!(mapping.len(), 5);
    subscriber.set_subscription_publisher(Some(Arc::new(Publisher(mapping))));
}

const RELATION_CATALOG: &str =
    include_str!("../../../../tests/parity/pg18/subscription_relation_catalog.expected.json");
const RELATION_CHANGES: &str =
    include_str!("../../../../tests/parity/pg18/subscription_relation_changes.expected.json");
const RELATION_TARGETS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_relation_targets.expected.json");
const RELATION_REFRESH: &str =
    include_str!("../../../../tests/parity/pg18/subscription_relation_refresh.expected.json");
const STATISTICS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_statistics.expected.json");
const STATISTICS_CATALOG: &str =
    include_str!("../../../../tests/parity/pg18/subscription_statistics_catalog.expected.json");
const STATISTICS_SNAPSHOT: &str =
    include_str!("../../../../tests/parity/pg18/subscription_statistics_snapshot.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn subscription_tables_follow_postgresql(
    #[case] provider: Provider,
    #[values(
        RELATION_CATALOG,
        RELATION_CHANGES,
        RELATION_TARGETS,
        RELATION_REFRESH,
        STATISTICS,
        STATISTICS_CATALOG,
        STATISTICS_SNAPSHOT
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("sync"));
    attach_publisher(&db);
    super::pg18_oracle::verify(&db, transcript);
}

pub(crate) fn orders(db: &Engine) -> (NonZeroU32, NonZeroU32) {
    let binding = db.sql(
        "SELECT srsubid, srrelid FROM pg_subscription_rel WHERE srrelid='transfer.orders'::regclass",
        &[],
    ).unwrap();
    assert_eq!(binding.rows.len(), 1);
    let oid = |column: &str| {
        let Value::Int(value) = &binding.rows[0][column] else {
            panic!("{column}")
        };
        NonZeroU32::new(u32::try_from(*value).unwrap()).unwrap()
    };
    (oid("srsubid"), oid("srrelid"))
}

pub(crate) fn create_orders(db: &Engine) {
    attach_publisher(db);
    db.sql(
        "CREATE SCHEMA transfer;
        CREATE TABLE transfer.prices (id integer primary key, total integer);
        CREATE TABLE transfer.orders (id integer primary key, price integer);
        CREATE TABLE transfer.orders_archive (id integer primary key, price integer)",
        &[],
    )
    .unwrap();
    db.sql(
        "CREATE SUBSCRIPTION shop CONNECTION 'dbname=uqa_remote user=uqa'
        PUBLICATION sales WITH (create_slot=false)",
        &[],
    )
    .unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn synchronization_is_transactional_and_bound_to_both_oids(#[case] provider: Provider) {
    use TableSyncProgress::{AppliedThrough, BeginCopy, FinishCopy, Synchronized};
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("positions"));
    create_orders(&db);
    let (subscription, table) = orders(&db);
    let advance = |event| db.advance_subscription_relation(subscription, table, event);
    let observe = || {
        db.sql(
        "SELECT srsubstate,srsublsn FROM pg_subscription_rel WHERE srrelid='transfer.orders'::regclass",
        &[],
    ).unwrap().rows
    };
    let initial = observe();
    assert_eq!(initial[0]["srsubstate"], Value::Str("i".into()));
    assert_eq!(advance(FinishCopy).unwrap_err().sqlstate(), Some("55000"));
    db.sql("BEGIN", &[]).unwrap();
    assert!(advance(BeginCopy).unwrap());
    assert!(!advance(BeginCopy).unwrap());
    assert_eq!(observe()[0]["srsubstate"], Value::Str("d".into()));
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(observe(), initial);
    assert!(advance(BeginCopy).unwrap());
    assert!(advance(FinishCopy).unwrap());
    assert_eq!(observe()[0]["srsubstate"], Value::Str("f".into()));
    let target = LogSequenceNumber(0x1_0000_0000);
    assert!(advance(Synchronized(target)).unwrap());
    assert!(!advance(AppliedThrough(LogSequenceNumber(target.0 - 1))).unwrap());
    let synchronized = observe();
    assert_eq!(synchronized[0]["srsubstate"], Value::Str("s".into()));
    assert_eq!(
        synchronized[0]["srsublsn"],
        Value::LogSequenceNumber(target)
    );
    let caught_up = LogSequenceNumber(target.0 + 1);
    assert!(advance(AppliedThrough(caught_up)).unwrap());
    let active = observe();
    assert_eq!(active[0]["srsubstate"], Value::Str("r".into()));
    assert_eq!(active[0]["srsublsn"], Value::LogSequenceNumber(caught_up));
    db.sql("DROP SUBSCRIPTION shop", &[]).unwrap();
    db.sql(
        "CREATE SUBSCRIPTION shop CONNECTION 'dbname=uqa_remote user=uqa'
        PUBLICATION sales WITH (create_slot=false)",
        &[],
    )
    .unwrap();
    assert_ne!(orders(&db).0, subscription);
    assert_eq!(advance(BeginCopy).unwrap_err().sqlstate(), Some("42704"));
    assert_eq!(observe(), initial);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn workers_publish_progress_and_retire_on_error_or_catalog_removal(#[case] provider: Provider) {
    use crate::{
        SubscriptionConflict as Conflict, SubscriptionEvent as Event, SubscriptionProgress,
        SubscriptionWorkerKind as Kind,
    };
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("apply"));
    create_orders(&db);
    let (sub, relation) = orders(&db);
    let rows = |sql: &str| db.sql(sql, &[]).unwrap().rows;
    let workers = || rows("SELECT * FROM pg_stat_subscription");
    let counts = || {
        rows("SELECT * FROM pg_stat_subscription_stats")
            .pop()
            .unwrap()
    };
    let active = || db.start_subscription_worker(sub, Kind::Apply);
    let applying = active().unwrap();
    assert!(active().is_err());
    let pid = db.backend_process_id();
    let now = uqa_core::clock_timestamp_micros();
    applying
        .progress(SubscriptionProgress {
            received_lsn: Some(LogSequenceNumber(0x1_0000_0001)),
            last_msg_send_time: Some(now - 1),
            last_msg_receipt_time: Some(now),
            latest_end_lsn: Some(LogSequenceNumber(0x1_0000_0002)),
            latest_end_time: Some(now),
        })
        .unwrap();
    let activity = workers();
    assert_eq!(activity.len(), 1);
    let row = &activity[0];
    assert_eq!(row["pid"], Value::Int(i64::from(pid)));
    assert_eq!(row["worker_type"], Value::Str("apply".into()));
    assert_eq!(row["leader_pid"], Value::Null);
    assert_eq!(row["relid"], Value::Null);
    assert_eq!(
        row["received_lsn"],
        Value::LogSequenceNumber(LogSequenceNumber(0x1_0000_0001))
    );
    assert_eq!(
        row["latest_end_lsn"],
        Value::LogSequenceNumber(LogSequenceNumber(0x1_0000_0002))
    );
    for column in [
        "last_msg_send_time",
        "last_msg_receipt_time",
        "latest_end_time",
    ] {
        assert_ne!(row[column], Value::Null);
    }
    for conflict in [
        Conflict::UpdateOriginDiffers,
        Conflict::UpdateExists,
        Conflict::UpdateMissing,
        Conflict::DeleteOriginDiffers,
        Conflict::DeleteMissing,
        Conflict::MultipleUniqueConflicts,
    ] {
        applying.report(Event::Conflict(conflict)).unwrap();
    }
    assert!(applying.report(Event::SyncError).is_err());
    applying
        .report(Event::ApplyError(Some(Conflict::InsertExists)))
        .unwrap();
    assert!(applying.report(Event::ApplyError(None)).is_err());
    assert_eq!(workers()[0]["pid"], Value::Null);
    let sync = db
        .start_subscription_worker(sub, Kind::TableSynchronization { relation })
        .unwrap();
    drop(applying);
    assert_eq!(workers()[0]["relid"], Value::Int(i64::from(relation.get())));
    assert!(sync.report(Event::ApplyError(None)).is_err());
    sync.report(Event::Conflict(Conflict::UpdateMissing))
        .unwrap();
    sync.progress(SubscriptionProgress::default()).unwrap();
    assert_eq!(counts()["sync_error_count"], Value::Int(0));
    sync.report(Event::SyncError).unwrap();
    assert!(sync.progress(SubscriptionProgress::default()).is_err());
    let observed = counts();
    assert_eq!(observed["confl_update_missing"], Value::Int(2));
    for field in [
        "apply_error_count",
        "sync_error_count",
        "confl_insert_exists",
        "confl_update_origin_differs",
        "confl_update_exists",
        "confl_delete_origin_differs",
        "confl_delete_missing",
        "confl_multiple_unique_conflicts",
    ] {
        assert_eq!(observed[field], Value::Int(1), "{field}");
    }
    let direct = rows(&format!(
        "SELECT * FROM pg_stat_get_subscription_stats({sub}::oid)"
    ));
    for (name, value) in &direct[0] {
        assert_eq!(&observed[name], value);
    }
    db.sql(
        "BEGIN;SELECT pg_stat_reset_subscription_stats(NULL);ROLLBACK",
        &[],
    )
    .unwrap();
    assert_eq!(counts()["apply_error_count"], Value::Int(0));
    assert_ne!(counts()["stats_reset"], Value::Null);
    let worker = active().unwrap();
    db.sql("BEGIN;ALTER SUBSCRIPTION shop DISABLE;ROLLBACK", &[])
        .unwrap();
    worker.progress(SubscriptionProgress::default()).unwrap();
    db.sql("ALTER SUBSCRIPTION shop SET (disable_on_error = true)", &[])
        .unwrap();
    worker
        .report(Event::ApplyError(Some(Conflict::InsertExists)))
        .unwrap();
    assert_eq!(
        rows("SELECT subenabled FROM pg_subscription")[0]["subenabled"],
        Value::Bool(false)
    );
    assert!(active().is_err());
    db.sql("ALTER SUBSCRIPTION shop ENABLE", &[]).unwrap();
    let worker = active().unwrap();
    db.sql("DROP SUBSCRIPTION shop", &[]).unwrap();
    assert!(workers().is_empty());
    assert!(worker.progress(SubscriptionProgress::default()).is_err());
    assert!(worker.report(Event::ApplyError(None)).is_err());
    assert_eq!(
        rows(&format!(
            "SELECT * FROM pg_stat_get_subscription_stats({sub}::oid)"
        ))[0]["apply_error_count"],
        Value::Int(0)
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn subscription_failure_survives_rollback_of_automatic_disable(#[case] provider: Provider) {
    use crate::{SubscriptionEvent, SubscriptionProgress, SubscriptionWorkerKind};

    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("disable"));
    create_orders(&db);
    let (sub, relation) = orders(&db);
    db.sql("ALTER SUBSCRIPTION shop SET (disable_on_error = true)", &[])
        .unwrap();
    let start = || {
        db.start_subscription_worker(
            sub,
            SubscriptionWorkerKind::TableSynchronization { relation },
        )
    };
    let worker = start().unwrap();
    let enabled = || {
        db.sql("SELECT subenabled FROM pg_subscription", &[])
            .unwrap()
            .rows[0]["subenabled"]
            .clone()
    };
    db.sql("BEGIN", &[]).unwrap();
    worker.report(SubscriptionEvent::SyncError).unwrap();
    assert_eq!(enabled(), Value::Bool(false));
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(enabled(), Value::Bool(true));
    assert!(worker.progress(SubscriptionProgress::default()).is_err());
    assert!(worker.report(SubscriptionEvent::SyncError).is_err());
    let stats = db
        .sql(
            "SELECT sync_error_count FROM pg_stat_subscription_stats",
            &[],
        )
        .unwrap();
    assert_eq!(stats.rows[0]["sync_error_count"], Value::Int(1));
    start()
        .unwrap()
        .progress(SubscriptionProgress::default())
        .unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn shared_worker_rows_respect_slot_ownership_and_leader_lifetime(#[case] provider: Provider) {
    use crate::{SubscriptionProgress, SubscriptionWorkerKind as Kind};
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("activity"));
    create_orders(&db);
    let (sub, relation) = orders(&db);
    let parallel = db.new_session().unwrap();
    let sync = db.new_session().unwrap();
    let pid = db.backend_process_id();
    let child = Kind::ParallelApply { leader_pid: pid };
    assert!(parallel.start_subscription_worker(sub, child).is_err());
    let leader = db.start_subscription_worker(sub, Kind::Apply).unwrap();
    let follower = parallel.start_subscription_worker(sub, child).unwrap();
    let copy = sync
        .start_subscription_worker(sub, Kind::TableSynchronization { relation })
        .unwrap();
    let query = |sql: &str| db.sql(sql, &[]).unwrap().rows;
    for id in ["NULL".to_string(), "0".into(), sub.to_string()] {
        let found = query(&format!(
            "SELECT * FROM pg_stat_get_subscription({id}::oid) ORDER BY worker_type"
        ));
        assert_eq!(found.len(), if id == sub.to_string() { 1 } else { 3 });
        assert_eq!(found[0]["pid"], Value::Int(i64::from(pid)));
    }
    let active = query("SELECT * FROM pg_stat_subscription ORDER BY worker_type");
    assert_eq!(active.len(), 3);
    assert_eq!(active[1]["leader_pid"], Value::Int(i64::from(pid)));
    assert_eq!(
        active[1]["pid"],
        Value::Int(i64::from(parallel.backend_process_id()))
    );
    assert_eq!(active[2]["relid"], Value::Int(i64::from(relation.get())));
    drop(leader);
    assert!(follower.progress(SubscriptionProgress::default()).is_err());
    assert_eq!(
        query("SELECT * FROM pg_stat_subscription")[0]["pid"],
        Value::Int(i64::from(sync.backend_process_id()))
    );
    db.sql("ALTER SUBSCRIPTION shop DISABLE", &[]).unwrap();
    assert!(copy.progress(SubscriptionProgress::default()).is_err());
    assert_eq!(
        query("SELECT * FROM pg_stat_subscription")[0]["pid"],
        Value::Null
    );
}
