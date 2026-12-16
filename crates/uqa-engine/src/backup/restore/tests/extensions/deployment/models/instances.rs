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
