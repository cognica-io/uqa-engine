//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{tests::providers::Provider, Engine};
use uqa_core::memory::{MemoryBudget, ProductionControl};
use uqa_core::{CancellationToken, Value};

#[test]
fn cached_sources_count_an_immutable_prepared_plan_once_across_aliases() {
    let db = Engine::new();
    db.sql("PREPARE first_source AS SELECT 123", &[]).unwrap();
    {
        let mut entries = db.session.prepared.write();
        let alias = entries["first_source"].clone();
        let name = ProductionControl::uncontrolled()
            .copy_text("second_source")
            .unwrap();
        entries.insert(name, alias);
    }
    let result = db.sql("SELECT used_bytes FROM pg_backend_memory_contexts WHERE name='CachedPlanSource' AND ident='PREPARE first_source AS SELECT 123' ORDER BY used_bytes", &[]).unwrap();
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.value_at(0, 0), Some(&Value::Int(0)));
    assert!(matches!(result.value_at(1, 0), Some(Value::Int(bytes)) if *bytes > 0));
}

#[test]
fn cursor_worker_and_holdable_rewind_share_the_declared_query_until_materialization() {
    let db = Engine::new();
    db.sql("BEGIN; DECLARE shared_input SCROLL CURSOR WITH HOLD FOR SELECT n FROM generate_series(1,20) AS n", &[]).unwrap();
    let input = db
        .session
        .portal_registry
        .read()
        .cursors()
        .find_map(|(cursor, input)| (cursor.name == "shared_input").then(|| input.clone()))
        .unwrap();
    let first = input.upgrade().unwrap();
    db.sql("FETCH 1 FROM shared_input", &[]).unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &input.upgrade().unwrap()));
    drop(first);
    assert!(input.upgrade().is_some());
    db.sql("COMMIT", &[]).unwrap();
    assert!(input.upgrade().is_none());
    assert_eq!(
        db.sql("FETCH NEXT FROM shared_input", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(2))
    );
    db.sql("CLOSE shared_input", &[]).unwrap();
}

#[test]
fn bounded_and_cancelled_snapshots_release_all_their_workspace() {
    let db = Engine::new();
    db.sql("PREPARE memory_budget_source AS SELECT 12", &[])
        .unwrap();
    let budget = MemoryBudget::new(128);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let error = db.session.backend_memory_contexts(&control).err().unwrap();
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(budget.used(), 0);
    token.cancel();
    let error = db.session.backend_memory_contexts(&control).err().unwrap();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert_eq!(budget.used(), 0);
    assert!(db
        .session
        .backend_memory_contexts(&ProductionControl::uncontrolled())
        .is_ok());
}

#[test]
fn a_savepoint_reports_the_notification_payload_it_retains_for_rollback() {
    let db = Engine::new();
    db.sql("BEGIN", &[]).unwrap();
    db.sql("SELECT pg_notify('context_notices',repeat('x',6000))", &[])
        .unwrap();
    db.sql("SAVEPOINT keep_notification", &[]).unwrap();
    let bytes = db.sql("SELECT used_bytes FROM pg_catalog.pg_backend_memory_contexts WHERE name='CurTransactionContext'", &[]).unwrap();
    {
        let frames = db.session.transactions.lock();
        let checkpoint = &frames.last().unwrap().savepoints.last().unwrap();
        let notice = checkpoint.pending_notifications.first().unwrap();
        assert_eq!(notice.payload.len(), 6000);
        let payload_bytes = i64::try_from(notice.payload.len() + notice.channel.len()).unwrap();
        assert!(matches!(bytes.value_at(0,0), Some(Value::Int(used)) if *used >= payload_bytes));
    }
    db.sql("RELEASE SAVEPOINT keep_notification", &[]).unwrap();
    let released = db.sql("SELECT count(*) FROM pg_catalog.pg_backend_memory_contexts WHERE name='CurTransactionContext'", &[]).unwrap();
    assert_eq!(released.value_at(0, 0), Some(&Value::Int(0)));
    db.sql("ROLLBACK", &[]).unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn live_sessions_observe_only_their_own_plans_and_open_cursors(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let first = provider.open(&dir.path().join("session-memory"));
    let second = match provider {
        Provider::Memory => Engine::new(),
        _ => first.new_session().unwrap(),
    };
    first.sql("PREPARE first_source AS SELECT 1", &[]).unwrap();
    second
        .sql("PREPARE second_source AS SELECT 2", &[])
        .unwrap();
    first
        .sql("BEGIN; DECLARE first_cursor CURSOR FOR SELECT 1", &[])
        .unwrap();
    second
        .sql("BEGIN; DECLARE second_cursor CURSOR FOR SELECT 2", &[])
        .unwrap();
    let query = "SELECT ident FROM pg_catalog.pg_backend_memory_contexts WHERE (name='PortalContext' AND ident IN ('first_cursor','second_cursor')) OR (name='CachedPlanSource' AND ident LIKE 'PREPARE %source%') ORDER BY ident COLLATE \"C\"";
    for (db, cursor, source) in [
        (&first, "first_cursor", "PREPARE first_source AS SELECT 1"),
        (
            &second,
            "second_cursor",
            "PREPARE second_source AS SELECT 2",
        ),
    ] {
        let rows = db.sql(query, &[]).unwrap();
        assert_eq!(rows.rows.len(), 2);
        assert_eq!(rows.value_at(0, 0), Some(&Value::Str(source.into())));
        assert_eq!(rows.value_at(1, 0), Some(&Value::Str(cursor.into())));
        db.sql("ROLLBACK", &[]).unwrap();
    }
}
