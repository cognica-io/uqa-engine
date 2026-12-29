//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exercise instance DDL and initialization together with ordinary SQL.

use super::super::super::{fails, model_records::scan_instance};
use super::super::{compare_live_and_restored, execute, startup, Arc, AtomicUsize, Provider};
use crate::Engine;
use std::num::NonZeroU32;
use uqa_sql::catalog::extensions::StoredModelInstance;
use uqa_storage::model_records::{ModelNamespace, ModelRecordKind};

const INSTALL: &str = "CREATE EXTENSION host_values";
const CREATE: &str = r#"CALL uqa_data_model.create_instance('public."Live:sample.v1"', 'host_values.host_readings', '{"interval":3}'::jsonb)"#;
const DROP: &str = r#"CALL uqa_data_model.drop_instance('public."Live:sample.v1"')"#;
const GRANT: &str =
    r#"CALL uqa_data_model.grant_operation('public."Live:sample.v1"', 'scan', 'reader')"#;

fn observe(db: &Engine) -> Vec<(String, StoredModelInstance)> {
    let instances: Vec<_> = db
        .durable
        .model_instances
        .read()
        .iter()
        .map(|(name, row)| (name.clone(), row.clone()))
        .collect();
    for (_, row) in &instances {
        assert_eq!(
            records(db, row),
            vec![(b"seed".to_vec(), b"value".to_vec())]
        );
    }
    instances
}

fn records(db: &Engine, row: &StoredModelInstance) -> Vec<(Vec<u8>, Vec<u8>)> {
    let namespace = ModelNamespace::new(row.object_id, row.storage_generation).unwrap();
    scan_instance(db, namespace, NonZeroU32::MIN, ModelRecordKind::Data)
}

fn open(provider: Provider, path: &std::path::Path) -> Engine {
    let db = provider.open_with_startup(
        path,
        startup("1", b"models", &Arc::new(AtomicUsize::default())),
    );
    execute(&db, INSTALL);
    db
}

#[rstest::rstest]
fn identity_and_initial_rows_follow_the_statement_transaction(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = open(provider, &path);
    fails(
        &db,
        "CALL uqa_data_model.create_instance('bad','host_values.host_readings','false'::jsonb)",
        "22023",
    );
    assert!(observe(&db).is_empty());
    execute(&db, "BEGIN READ ONLY");
    fails(&db, CREATE, "25006");
    execute(&db, "ROLLBACK");
    execute(&db, CREATE);
    let original = observe(&db);
    assert_eq!(original.len(), 1);
    let (_, row) = &original[0];
    fails(&db, CREATE, "42710");
    fails(&db, "DROP EXTENSION host_values", "2BP01");
    execute(&db, "BEGIN; SAVEPOINT prior");
    execute(&db, DROP);
    assert!(observe(&db).is_empty());
    assert!(records(&db, row).is_empty());
    execute(&db, "ROLLBACK TO prior; COMMIT");
    assert_eq!(observe(&db), original);
    execute(&db, DROP);
    execute(&db, CREATE);
    assert_ne!(observe(&db)[0].1.object_id, row.object_id);
    assert!(records(&db, row).is_empty());
    execute(&db, "DROP EXTENSION host_values CASCADE");
    assert!(observe(&db).is_empty());
}

#[derive(Debug, Copy, Clone)]
enum Cut {
    Add,
    Move,
    Revoke,
    Drop,
    Unchanged,
}

#[rstest::rstest]
fn model_instance_backup(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Cut::Add, Cut::Move, Cut::Revoke, Cut::Drop, Cut::Unchanged)] cut: Cut,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = open(provider, path);
            execute(&db, "CREATE SCHEMA other; CREATE ROLE reader");
            if !matches!(cut, Cut::Add) {
                execute(&db, CREATE);
                execute(&db, GRANT);
            }
            (db, ())
        },
        |db| match cut {
            Cut::Add => {
                execute(db, CREATE);
                execute(db, GRANT);
            }
            Cut::Move => {
                execute(
                    db,
                    r#"CALL uqa_data_model.rename_instance('"Live:sample.v1"', 'meters');
                        CALL uqa_data_model.set_schema('meters', 'other');
                        ALTER SCHEMA other RENAME TO renamed;
                        ALTER ROLE reader RENAME TO renamed_reader"#,
                );
            }
            Cut::Revoke => {
                execute(
                    db,
                    r#"CALL uqa_data_model.revoke_operation('"Live:sample.v1"', 'scan', 'reader'); DROP ROLE reader"#,
                );
            }
            Cut::Drop => {
                execute(db, DROP);
            }
            Cut::Unchanged => {}
        },
        |db, _| observe(db),
    );
    match cut {
        Cut::Add => {
            assert!(before.is_empty());
            assert_eq!(after[0].1.grants.len(), 1);
        }
        Cut::Move => {
            assert_ne!(before[0].0, after[0].0);
            assert!(after[0].0.ends_with(":meters"));
            assert_eq!(before[0].1, after[0].1);
        }
        Cut::Revoke => {
            assert_eq!(before[0].1.grants.len(), 1);
            assert!(after[0].1.grants.is_empty());
        }
        Cut::Drop => assert!(after.is_empty()),
        Cut::Unchanged => assert_eq!(before, after),
    }
}

#[rstest::rstest]
fn grants_and_ownership_bind_role_incarnations(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = open(provider, &directory.path().join("db"));
    execute(
        &db,
        "CREATE ROLE reader; CREATE ROLE recipient; CREATE ROLE successor",
    );
    execute(&db, CREATE);
    execute(&db, GRANT);
    let original = observe(&db)[0].1.clone();
    assert_eq!(original.grants[0].grantor, original.owner);
    fails(&db, "DROP ROLE reader", "2BP01");
    execute(
        &db,
        "ALTER ROLE reader RENAME TO renamed; CREATE ROLE reader",
    );
    execute(&db, GRANT);
    assert_eq!(observe(&db)[0].1.grants.len(), 2);
    execute(&db, "DROP OWNED BY reader; DROP ROLE reader");
    assert_eq!(observe(&db)[0].1, original);
    execute(&db, "SET ROLE renamed");
    fails(&db, DROP, "42501");
    execute(&db, "RESET ROLE");
    execute(
        &db,
        r#"CALL uqa_data_model.set_owner('"Live:sample.v1"', 'recipient')"#,
    );
    let transferred = observe(&db)[0].1.clone();
    assert_ne!(transferred.owner, original.owner);
    assert_eq!(transferred.grants[0].grantor, transferred.owner);
    execute(
        &db,
        "REASSIGN OWNED BY recipient TO successor; DROP ROLE recipient",
    );
    assert_ne!(observe(&db)[0].1.owner, transferred.owner);
    execute(
        &db,
        "DROP OWNED BY successor; DROP ROLE successor; DROP ROLE renamed",
    );
    assert!(observe(&db).is_empty());
}

#[test]
fn procedure_binding_and_selector_quoting_are_independent() {
    let directory = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &directory.path().join("db"));
    execute(
        &db,
        r#"CREATE PROCEDURE public.create_instance(text,text,jsonb)
                   LANGUAGE SQL AS 'INSERT INTO host_item VALUES (1)';
                   CREATE PROCEDURE "uqa_data_model.create_instance"()
                   LANGUAGE SQL AS 'INSERT INTO host_item VALUES (2)';
                   CALL public.create_instance('a', 'b', '{}'::jsonb);
                   CALL "uqa_data_model.create_instance"()"#,
    );
    assert_eq!(execute(&db, "SELECT * FROM host_item").len(), 2);
    assert!(observe(&db).is_empty());
    fails(
        &db,
        "CALL uqa_data_model.create_instance('a', 'b')",
        "42883",
    );
    fails(
        &db,
        "CALL uqa_data_model.create_instance('a', 'host_values.host_readings', 3)",
        "42883",
    );
    fails(
        &db,
        "CALL uqa_data_model.create_instance('a', 'host_values.missing', '{}')",
        "42704",
    );
    fails(
        &db,
        "CALL uqa_data_model.create_instance('a.b.c', 'host_values.host_readings', '{}')",
        "42602",
    );
    execute(&db, CREATE);
    execute(
        &db,
        r#"CREATE SCHEMA elsewhere;
        CALL uqa_data_model.create_instance('elsewhere."Live:sample.v1"', 'host_values.host_readings', '{}');
        SET search_path TO elsewhere, public;
        CALL uqa_data_model.drop_instance('"Live:sample.v1"')"#,
    );
    assert_eq!(observe(&db).len(), 1);
    execute(&db, DROP);
    assert!(observe(&db).is_empty());
}

const APPLY: &str = r#"CALL uqa_data_model.apply('"Live:sample.v1"', 'append', '[1,2]'::jsonb)"#;
const PERMIT: &str =
    r#"CALL uqa_data_model.grant_operation('"Live:sample.v1"', 'append', 'reader')"#;
const UPGRADE: &str =
    r#"CALL uqa_data_model.upgrade_instance('"Live:sample.v1"', 2, '{"interval":4}')"#;

fn instance(db: &Engine) -> StoredModelInstance {
    let rows = db.durable.model_instances.read();
    assert_eq!(rows.len(), 1);
    let instance = rows.values().next().unwrap().clone();
    instance
}

#[rstest::rstest]
fn model_commands_respect_grants_and_publish_only_after_validation(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = open(provider, &directory.path().join("db"));
    execute(&db, "CREATE ROLE reader");
    execute(&db, CREATE);
    execute(&db, GRANT);
    execute(&db, "SET ROLE reader");
    fails(&db, APPLY, "42501");
    execute(&db, "RESET ROLE");
    execute(&db, PERMIT);
    execute(
        &db,
        "ALTER ROLE reader RENAME TO permitted; CREATE ROLE reader; SET ROLE reader",
    );
    fails(&db, APPLY, "42501");
    execute(&db, "RESET ROLE");
    let original = observe(&db);
    fails(
        &db,
        r#"CALL uqa_data_model.apply('"Live:sample.v1"', 'narrow', 'null'::jsonb)"#,
        "22003",
    );
    assert_eq!(observe(&db), original);
    let session_role = execute(&db, "SELECT current_user");
    execute(&db, "SET ROLE permitted; BEGIN; SAVEPOINT before_write");
    fails(
        &db,
        r#"CALL uqa_data_model.apply('"Live:sample.v1"', 'append', 'false')"#,
        "22023",
    );
    execute(&db, "ROLLBACK TO before_write");
    let limited_role = execute(&db, "SELECT current_user");
    assert_ne!(limited_role, session_role);
    assert_eq!(observe(&db), original);
    execute(&db, APPLY);
    assert_eq!(records(&db, &original[0].1).len(), 2);
    execute(&db, "ROLLBACK");
    assert_eq!(observe(&db), original);
    // The rolled-back multi-statement transaction included SET ROLE.
    assert_eq!(execute(&db, "SELECT current_user"), session_role);
    execute(&db, "SET ROLE permitted");
    assert_eq!(execute(&db, "SELECT current_user"), limited_role);
    execute(&db, APPLY);
    fails(&db, UPGRADE, "42501");
    execute(&db, "RESET ROLE");
    let snapshot = records(&db, &original[0].1);
    assert_eq!(snapshot.len(), 2);
    fails(
        &db,
        r#"CALL uqa_data_model.upgrade_instance('"Live:sample.v1"', 2, 'false')"#,
        "22023",
    );
    assert_eq!(instance(&db), original[0].1);
    assert_eq!(records(&db, &original[0].1), snapshot);
    execute(&db, "BEGIN; SAVEPOINT before_upgrade");
    execute(&db, UPGRADE);
    let upgraded = instance(&db);
    assert_eq!(
        records(&db, &upgraded),
        vec![(b"item".to_vec(), b"migrated".to_vec())]
    );
    assert!(records(&db, &original[0].1).is_empty());
    execute(&db, "ROLLBACK TO before_upgrade; COMMIT");
    assert_eq!(instance(&db), original[0].1);
    assert_eq!(records(&db, &original[0].1), snapshot);
    assert!(records(&db, &upgraded).is_empty());
    execute(&db, UPGRADE);
    fails(
        &db,
        r#"CALL uqa_data_model.upgrade_instance('"Live:sample.v1"', 1, '{}')"#,
        "22023",
    );
    assert_eq!(
        records(&db, &instance(&db)),
        vec![(b"item".to_vec(), b"migrated".to_vec())]
    );
}

#[rstest::rstest]
fn model_command_backup(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(false, true)] upgrade: bool,
) {
    let ((prior, before), (current, after)) = compare_live_and_restored(
        provider,
        |path| {
            let db = open(provider, path);
            execute(&db, "CREATE ROLE reader");
            execute(&db, CREATE);
            execute(&db, PERMIT);
            execute(&db, scans::PERMIT_READ);
            execute(&db, scans::CREATE_VIEW);
            execute(&db, "CREATE VIEW model_formats AS SELECT instance_id, format_id FROM uqa_data_model.instances()");
            if upgrade {
                execute(&db, APPLY);
            }
            (db, ())
        },
        |db| {
            execute(db, if upgrade { UPGRADE } else { APPLY });
        },
        |db, _| {
            let row = instance(db);
            let data = records(db, &row);
            let report = execute(db, "SELECT * FROM model_formats");
            let projected = execute(db, "SELECT * FROM current_readings ORDER BY label");
            execute(db, "SET ROLE reader");
            let direct = execute(db, scans::SCAN);
            execute(db, "RESET ROLE");
            assert_eq!(direct, projected);
            assert_eq!(projected.len(), data.len());
            for (result, (key, payload)) in projected.iter().zip(&data) {
                assert_eq!(
                    result["label"],
                    uqa_core::Value::Str(String::from_utf8(key.clone()).unwrap())
                );
                assert_eq!(
                    result["units"],
                    uqa_core::Value::Int(i64::try_from(payload.len()).unwrap() + 1)
                );
            }
            assert_eq!(report.len(), 1);
            assert_eq!(
                report[0]["instance_id"],
                uqa_core::Value::Bytes(row.object_id.to_vec())
            );
            assert_eq!(
                report[0]["format_id"],
                uqa_core::Value::Int(i64::from(row.format.get()))
            );
            (row, data)
        },
    );
    assert_eq!(prior.oid, current.oid);
    assert_eq!(prior.object_id, current.object_id);
    assert_eq!(prior.grants, current.grants);
    let item = (b"item".to_vec(), b"appended".to_vec());
    if upgrade {
        assert!(before.contains(&item));
        assert_ne!(prior.format, current.format);
        assert_eq!(prior.schema_generation, current.schema_generation);
        assert_ne!(prior.index_generation, current.index_generation);
        assert_ne!(prior.storage_generation, current.storage_generation);
        assert_eq!(after, vec![(b"item".to_vec(), b"migrated".to_vec())]);
    } else {
        assert_eq!(prior, current);
        assert_eq!(before, vec![(b"seed".to_vec(), b"value".to_vec())]);
        assert_eq!(after.len(), 2);
        assert!(after.contains(&item));
    }
}

#[rstest::rstest]
fn model_reports_use_the_selected_catalog_snapshot(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::default());
    let db = provider.open_with_startup(&dir.path().join("db"), startup("1", b"models", &calls));
    // Opening the statistics session validates each installed model using
    // the same callback registry. Keep that work outside the report reads.
    db.drive_statistics_manually();
    execute(&db, INSTALL);
    let list =
        "SELECT instance_id, instance_name, format_id, model_name FROM uqa_data_model.instances()";
    let operations="SELECT i.instance_name, o.operation_name, o.kind, o.argument_count, o.path_count FROM uqa_data_model.instances() AS i JOIN uqa_data_model.operations() AS o ON i.instance_oid = o.instance_oid ORDER BY o.operation_id";
    assert!(execute(&db, list).is_empty());
    execute(&db, CREATE);
    if db.storage.provider.is_some() {
        let prior = calls.load(super::super::Ordering::Relaxed);
        let maintenance = db.open_test_maintenance_session();
        assert_eq!(
            calls.load(super::super::Ordering::Relaxed) - prior,
            maintenance.durable.model_instances.read().len()
        );
    }
    let before = calls.load(super::super::Ordering::Relaxed);
    let original = execute(&db, list);
    assert_eq!(original.len(), 1);
    assert_eq!(
        original[0]["instance_id"],
        Value::Bytes(instance(&db).object_id.to_vec())
    );
    assert_eq!(
        original[0]["model_name"],
        Value::Str("host_readings".into())
    );
    assert_eq!(
        original[0]["instance_name"],
        Value::Str("Live:sample.v1".into())
    );
    assert_eq!(original[0]["format_id"], Value::Int(1));
    let rows = execute(&db, operations);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["kind"], Value::Str("scan".into()));
    assert_eq!(rows[0]["path_count"], Value::Int(1));
    assert_eq!(rows[1]["kind"], Value::Str("command".into()));
    assert_eq!(rows[1]["argument_count"], Value::Int(1));
    assert_eq!(rows[1]["operation_name"], Value::Str("append".into()));
    assert_eq!(calls.load(super::super::Ordering::Relaxed), before);
    fails(&db, "SELECT * FROM uqa_data_model.instances(1)", "42883");
    execute(&db, "BEGIN; SAVEPOINT prior");
    execute(&db, DROP);
    assert!(execute(&db, operations).is_empty());
    execute(&db, "ROLLBACK TO prior; COMMIT");
    assert_eq!(execute(&db, list), original);
    execute(&db, APPLY);
    execute(&db, UPGRADE);
    let upgraded = execute(&db, list);
    assert_eq!(upgraded[0]["format_id"], Value::Int(2));
    assert_eq!(upgraded[0]["instance_id"], original[0]["instance_id"]);
    execute(
        &db,
        "CREATE VIEW public.report AS SELECT * FROM uqa_data_model.operations()",
    );
    assert_eq!(
        execute(&db, "SELECT * FROM public.report").len(),
        rows.len()
    );
}

mod scans;
mod statistics;
