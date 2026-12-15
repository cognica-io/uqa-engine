//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const CATALOG: &str =
    include_str!("../../../../tests/parity/pg18/subscription_catalog.expected.json");
const COMMANDS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_commands.expected.json");
const PERMISSIONS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_permissions.expected.json");
const DEPENDENCIES: &str =
    include_str!("../../../../tests/parity/pg18/subscription_dependencies.expected.json");
const IDENTITY: &str =
    include_str!("../../../../tests/parity/pg18/subscription_identity.expected.json");
const POSITIONS_AND_CONNECTIONS: &str = include_str!(
    "../../../../tests/parity/pg18/subscription_positions_and_connections.expected.json"
);
const OWNERS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_owners.expected.json");

const CONNECTION_URIS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_connection_uris.expected.json");
const OPTION_ERRORS: &str =
    include_str!("../../../../tests/parity/pg18/subscription_option_errors.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn subscription_commands_match_postgresql(
    #[case] provider: usize,
    #[values(
        CATALOG,
        COMMANDS,
        PERMISSIONS,
        DEPENDENCIES,
        IDENTITY,
        POSITIONS_AND_CONNECTIONS,
        OWNERS,
        CONNECTION_URIS,
        OPTION_ERRORS
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("subscriptions"));
    crate::pg18_oracle::verify(&db, transcript);
}

use std::sync::Arc;
use uqa_core::memory::ProductionControl;
use uqa_engine::{PublisherOperation, SubscriptionPublisher};
use uqa_sql::{catalog::subscriptions::StoredSubscription, SQLError};

#[derive(Default)]
struct Publisher {
    calls: std::sync::Mutex<Vec<(u32, PublisherOperation)>>,
}

impl SubscriptionPublisher for Publisher {
    fn tables(
        &self,
        subscription: &StoredSubscription,
        visit: &mut dyn uqa_engine::SubscriptionTables,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        if subscription
            .publications
            .iter()
            .any(|name| name == "returned_items")
        {
            assert_eq!(
                subscription.publications,
                ["prices", "orders", "returned_items"]
            );
            return Err(SQLError::Routine {
                sqlstate: "08006".into(),
                message: "publisher disconnected".into(),
            });
        }
        assert_eq!(subscription.publications, ["prices", "orders"]);
        visit(&uqa_core::RelationIdentity::new("public", "orders"))
    }

    fn apply(
        &self,
        subscription: &StoredSubscription,
        operation: PublisherOperation,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        assert!(!format!("{subscription:?}").contains(&subscription.connection));
        assert_eq!(subscription.publications, ["prices", "orders"]);
        match operation {
            PublisherOperation::Create => {
                assert_eq!(subscription.relations.len(), 1);
                assert_eq!(
                    subscription.relations[0].state(),
                    uqa_sql::catalog::subscriptions::SubscriptionRelationState::Ready
                );
            }
            PublisherOperation::AlterSlot { .. } => assert!(!subscription.failover),
            PublisherOperation::Drop => {}
        }
        self.calls
            .lock()
            .unwrap()
            .push((subscription.oid.get(), operation));
        Ok(())
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn publisher_operations_use_the_locked_subscription_and_roll_back_on_error(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("publisher"));
    let create = "CREATE SUBSCRIPTION sales CONNECTION 'dbname=source'
                  PUBLICATION prices,orders WITH (copy_data=false)";
    assert_eq!(db.sql(create, &[]).unwrap_err().sqlstate(), Some("08006"));
    for query in [
        "SELECT * FROM pg_subscription",
        "SELECT * FROM pg_replication_origin",
    ] {
        assert!(db.sql(query, &[]).unwrap().rows.is_empty());
    }
    let publisher = Arc::new(Publisher::default());
    db.set_subscription_publisher(Some(publisher.clone()));
    let missing = db.sql(create, &[]).unwrap_err();
    assert_eq!(missing.sqlstate(), Some("42P01"));
    assert!(publisher.calls.lock().unwrap().is_empty());
    db.sql("CREATE TABLE orders(id integer PRIMARY KEY)", &[])
        .unwrap();
    db.sql(create, &[]).unwrap();
    let visible = || {
        db.sql(
            "SELECT s.oid,s.subpublications,o.roident FROM pg_catalog.pg_subscription s
             JOIN pg_catalog.pg_replication_origin o ON o.roname='pg_'||s.oid::text",
            &[],
        )
        .unwrap()
        .rows
    };
    let initial = visible();
    assert_eq!(initial.len(), 1);
    let origin = " FROM pg_subscription WHERE subname='sales'";
    let position = || {
        db.sql(
            &format!("SELECT pg_replication_origin_progress('pg_'||oid::text,false)::text AS pos{origin}"),
            &[],
        )
        .unwrap()
        .rows[0]["pos"].clone()
    };
    db.sql(
        &format!("SELECT pg_replication_origin_advance('pg_'||oid::text,'A/B'::pg_lsn){origin}"),
        &[],
    )
    .unwrap();
    let initial_position = position();
    assert_eq!(initial_position, uqa_core::Value::Str("A/B".into()));
    db.sql(
        &format!("SELECT pg_replication_origin_session_setup('pg_'||oid::text){origin}"),
        &[],
    )
    .unwrap();
    let direct = db
        .sql(
            &format!("SELECT pg_replication_origin_drop('pg_'||oid::text){origin}"),
            &[],
        )
        .unwrap_err();
    assert_eq!(direct.sqlstate(), Some("55006"));
    db.sql("SET statement_timeout = '1s'", &[]).unwrap();
    let blocked = db.sql("DROP SUBSCRIPTION sales", &[]).unwrap_err();
    db.reset_variable("statement_timeout").unwrap();
    assert_eq!(blocked.sqlstate(), Some("57014"));
    assert_eq!(position(), initial_position);
    assert_eq!(publisher.calls.lock().unwrap().len(), 1);
    assert_eq!(visible(), initial);
    db.sql("SELECT pg_replication_origin_session_reset()", &[])
        .unwrap();
    db.set_subscription_publisher(None);
    let failed_drop = db.sql("DROP SUBSCRIPTION sales", &[]).unwrap_err();
    assert_eq!(failed_drop.sqlstate(), Some("08006"));
    assert_eq!(position(), uqa_core::Value::Null);
    assert_eq!(visible(), initial);
    db.set_subscription_publisher(Some(publisher.clone()));
    let err = db
        .sql(
            "ALTER SUBSCRIPTION sales ADD PUBLICATION returned_items",
            &[],
        )
        .unwrap_err();
    assert_eq!(err.to_string(), "publisher disconnected");
    assert_eq!(visible(), initial);
    db.sql("ALTER SUBSCRIPTION sales DISABLE", &[]).unwrap();
    db.sql("ALTER SUBSCRIPTION sales SET (failover=true)", &[])
        .unwrap();
    db.sql("DROP SUBSCRIPTION sales", &[]).unwrap();
    assert!(visible().is_empty());
    let calls = publisher.calls.lock().unwrap();
    let id = calls[0].0;
    assert_eq!(initial[0]["oid"], uqa_core::Value::Int(i64::from(id)));
    assert_eq!(
        &*calls,
        &[
            (id, PublisherOperation::Create),
            (
                id,
                PublisherOperation::AlterSlot {
                    disable_two_phase: false,
                    failover: Some(true)
                }
            ),
            (id, PublisherOperation::Drop),
        ]
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn subscription_drop_waits_for_the_origin_owner_before_contacting_the_publisher(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("origin_wait"));
    let publisher = Arc::new(Publisher::default());
    db.set_subscription_publisher(Some(publisher.clone()));
    db.sql("CREATE SUBSCRIPTION sales CONNECTION 'dbname=source' PUBLICATION prices,orders WITH (connect=false)", &[]).unwrap();
    let owner = db.new_session().unwrap();
    let observer = db.new_session().unwrap();
    owner.sql("SELECT pg_replication_origin_session_setup('pg_'||oid::text) FROM pg_subscription WHERE subname='sales'", &[]).unwrap();
    let pid = db.backend_process_id();
    let worker = std::thread::spawn(move || db.sql("DROP SUBSCRIPTION sales", &[]));
    super::backend_activity::wait_for_event(
        &observer,
        &[uqa_sql::SQLParam::Scalar(uqa_core::Value::Int(i64::from(
            pid,
        )))],
        "ReplicationOriginDrop",
    );
    assert!(publisher.calls.lock().unwrap().is_empty());
    owner
        .sql("SELECT pg_replication_origin_session_reset()", &[])
        .unwrap();
    worker.join().unwrap().unwrap();
    assert!(matches!(
        publisher.calls.lock().unwrap().as_slice(),
        [(_, PublisherOperation::Drop)]
    ));
    for name in ["pg_subscription", "pg_replication_origin"] {
        assert!(observer
            .sql(&format!("SELECT * FROM {name}"), &[])
            .unwrap()
            .rows
            .is_empty());
    }
}
