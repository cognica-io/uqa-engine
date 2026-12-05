//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{capture_provider, destination};
use super::*;
use crate::tests::providers::Provider;
use uqa_core::RelationIdentity;
use uqa_sql::ast::{ColumnDef, Expr};

mod corruption;
mod preserved;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_constraint_bindings_reject_non_boolean_checks_before_activation(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    source
        .sql("CREATE TABLE items(id integer CHECK(id > 0))", &[])
        .unwrap();
    let name = RelationIdentity::new("public", "items");
    let root = if let Some(persistent) = source.storage.provider.clone() {
        drop(source);
        let session = persistent.open_session().unwrap();
        let mut table = session
            .catalog
            .load_tables()
            .unwrap()
            .into_iter()
            .find(|table| table.relation == name)
            .unwrap();
        let mut columns: Vec<ColumnDef> = serde_json::from_str(&table.columns_json).unwrap();
        columns[0].check = Some(Expr::Column("id".into()));
        table.columns_json = serde_json::to_string(&columns).unwrap();
        session.catalog.save_table(&table).unwrap();
        drop(session);
        capture_provider(persistent.as_ref(), &repository)
    } else {
        source
            .storage
            .tables
            .read()
            .get(&name)
            .unwrap()
            .columns
            .write()
            .edit(|columns| {
                columns[0].check = Some(Expr::Column("id".into()));
                Ok(())
            })
            .unwrap();
        let root = capture(&source, &repository, None);
        drop(source);
        root
    };
    reject_archive(
        provider,
        &repository,
        root,
        &directory.path().join("restored"),
        "boolean",
    );
}

fn reject_archive(
    provider: Provider,
    repository: &LocalRepository,
    root: BackupRoot,
    path: &std::path::Path,
    expected: &str,
) {
    let control = StorageReadControl::with_limit(32 << 20);
    let authority = Engine::new();
    let mut job = authority
        .begin_restore(
            repository,
            root.backup(),
            destination(provider, path),
            RestoreOptions::new(16 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    let mut failure = None;
    for _ in 0..65536 {
        match job.advance(1024) {
            Err(error) => {
                failure = Some(error);
                break;
            }
            Ok(RestorePhase::Reading | RestorePhase::Validating) => (),
            Ok(phase) => panic!("{provider:?}: invalid CHECK reached {phase:?}"),
        }
    }
    let error = failure.expect("constraint validation must finish");
    assert!(
        error.to_string().contains(expected),
        "{provider:?}: {error}"
    );
    assert_eq!(job.phase(), RestorePhase::Failed);
    assert!(!path.exists());
    assert_eq!(control.memory().used(), 0);
    assert!(matches!(job.publish(), Err(BackupError::Finished)));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn foreign_key_operator_identities_survive_full_and_incremental_restore(
    #[case] provider: Provider,
) {
    let (initial, changed) = super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE parent_codes (byte pg_catalog.\"char\" PRIMARY KEY);
                CREATE TABLE parent_pairs (a smallint, b integer, PRIMARY KEY (b,a));
                CREATE TABLE child_codes (c pg_catalog.\"char\" CONSTRAINT old_code REFERENCES parent_codes);
                CREATE TABLE child_pairs (p bigint,q smallint,
                    CONSTRAINT stable_pair FOREIGN KEY (p,q) REFERENCES parent_pairs(a,b));
                INSERT INTO parent_codes VALUES ('x');
                INSERT INTO child_codes VALUES ('x')", &[]).unwrap();
        },
        |db| {
            db.sql("ALTER TABLE child_codes DROP CONSTRAINT old_code;
                ALTER TABLE child_codes ADD CONSTRAINT new_code FOREIGN KEY(c) REFERENCES parent_codes;
                CREATE TABLE parent_names (n name PRIMARY KEY);
                CREATE TABLE child_names (n text CONSTRAINT new_name REFERENCES parent_names);
                INSERT INTO parent_names VALUES ('value');
                INSERT INTO child_names VALUES ('value')", &[]).unwrap();
        },
        |db| {
            db.sql(
                "SELECT conname::text AS name, conpfeqop::text AS p_f, conppeqop::text AS p_p,
                conffeqop::text AS f_f FROM pg_constraint WHERE contype='f' ORDER BY conname",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    let fields =
        |row: &uqa_sql::ResultRow| ["name", "p_f", "p_p", "f_f"].map(|key| row[key].clone());
    let expected = |values: [&str; 4]| values.map(|value| uqa_core::Value::Str(value.into()));
    let pair = expected(["stable_pair", "{1862,533}", "{94,96}", "{410,94}"]);
    assert_eq!(
        initial.iter().map(fields).collect::<Vec<_>>(),
        [expected(["old_code", "{92}", "{92}", "{92}"]), pair.clone(),]
    );
    assert_eq!(
        changed.iter().map(fields).collect::<Vec<_>>(),
        [
            expected(["new_code", "{92}", "{92}", "{92}"]),
            expected(["new_name", "{254}", "{93}", "{98}"]),
            pair,
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restores_enforce_a_stored_character_foreign_key(
    #[case] provider: Provider,
) {
    let (initial, changed) = super::providers::compare_source_restores(
        provider,
        |path| {
            let source = provider.open(path);
            source.sql("CREATE TABLE parent(k character(8) PRIMARY KEY);
                CREATE TABLE child(id integer PRIMARY KEY, v character(8) CONSTRAINT stored_key REFERENCES parent(k));
                INSERT INTO parent VALUES ('a'), ('b'), ('c')", &[]).unwrap();
            let child = RelationIdentity::new("public", "child");
            // Reconstruct the name column of a pre-existing reference. Its stored equality operator compares blank-padded strings.
            let source = if let Some(persistent) = source.storage.provider.clone() {
                drop(source);
                let session = persistent.open_session().unwrap();
                let mut table = session
                    .catalog
                    .load_tables()
                    .unwrap()
                    .into_iter()
                    .find(|table| table.relation == child)
                    .unwrap();
                let mut columns: Vec<ColumnDef> =
                    serde_json::from_str(&table.columns_json).unwrap();
                columns[1].ty = uqa_sql::ColumnType::Name;
                table.columns_json = serde_json::to_string(&columns).unwrap();
                session.catalog.save_table(&table).unwrap();
                drop(session);
                Engine::from_persistent_provider(persistent).unwrap()
            } else {
                source
                    .storage
                    .tables
                    .read()
                    .get(&child)
                    .unwrap()
                    .columns
                    .write()
                    .edit(|columns| {
                        columns[1].ty = uqa_sql::ColumnType::Name;
                        Ok(())
                    })
                    .unwrap();
                source
            };
            source
                .sql("INSERT INTO child VALUES (1, 'a'), (2, 'b'), (3, 'c')", &[])
                .unwrap();
            source
        },
        |db| {
            db.sql(
                "UPDATE child SET v='c ' WHERE id=2; DELETE FROM child WHERE id=3;
                INSERT INTO child VALUES (4, 'b')",
                &[],
            )
            .unwrap();
        },
        |db| {
            for sql in [
                "INSERT INTO child VALUES (5, 'absent')",
                "DELETE FROM parent WHERE k='a'",
            ] {
                assert_eq!(
                    db.sql(sql, &[]).unwrap_err().sqlstate(),
                    Some("23503"),
                    "{sql}"
                );
            }
            db.sql(
                "SELECT id, pg_typeof(v)::text AS ty, v::text AS v,
                (SELECT conpfeqop::text FROM pg_constraint WHERE conname='stored_key') AS op
                FROM child ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    let fields = |row: &uqa_sql::ResultRow| ["id", "ty", "v", "op"].map(|field| row[field].clone());
    let expected = |id, value: &str| {
        [
            uqa_core::Value::Int(id),
            uqa_core::Value::Str("name".into()),
            uqa_core::Value::Str(value.into()),
            uqa_core::Value::Str("{1054}".into()),
        ]
    };
    assert_eq!(
        initial.iter().map(fields).collect::<Vec<_>>(),
        [expected(1, "a"), expected(2, "b"), expected(3, "c")]
    );
    assert_eq!(
        changed.iter().map(fields).collect::<Vec<_>>(),
        [expected(1, "a"), expected(2, "c "), expected(4, "b")]
    );
}
