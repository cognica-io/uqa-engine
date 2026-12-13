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
    fn apply(
        &self,
        subscription: &StoredSubscription,
        operation: PublisherOperation,
        _tables: Option<&mut dyn uqa_engine::SubscriptionTables>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        assert!(!format!("{subscription:?}").contains(&subscription.connection));
        if matches!(operation, PublisherOperation::Refresh { .. }) {
            assert_eq!(
                subscription.publications,
                ["prices", "orders", "returned_items"]
            );
        } else {
            assert_eq!(subscription.publications, ["prices", "orders"]);
        }
        self.calls
            .lock()
            .unwrap()
            .push((subscription.oid.get(), operation));
        if matches!(operation, PublisherOperation::Refresh { .. }) {
            return Err(SQLError::Routine {
                sqlstate: "08006".into(),
                message: "publisher disconnected".into(),
            });
        }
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
            (
                id,
                PublisherOperation::Create {
                    create_slot: true,
                    copy_data: false
                }
            ),
            (id, PublisherOperation::Refresh { copy_data: true }),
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
