//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::destination;
use super::routine_bodies::{capture_changed_definition, reject};
use super::*;
use crate::tests::providers::Provider;
use uqa_sql::ast::{Expr, FunctionBody, Statement};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_trigger_handler_and_shadowing_return_type_identities(#[case] provider: Provider) {
    let (before, after) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA handlers;
                 CREATE TYPE handlers.trigger AS ENUM ('row');
                 CREATE TYPE handlers.event_trigger AS ENUM ('before', 'after');
                 CREATE FUNCTION handlers.kept(v text) RETURNS handlers.trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN v::handlers.trigger; END $$;
                 CREATE FUNCTION handlers.changed() RETURNS handlers.event_trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN 'before'::handlers.event_trigger; END $$;
                 CREATE FUNCTION handlers.row_handler() RETURNS pg_catalog.trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
                 CREATE FUNCTION handlers.removed() RETURNS pg_catalog.event_trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$;
                 SET check_function_bodies = off;
                 CREATE FUNCTION handlers.strict_handler(integer) RETURNS pg_catalog.event_trigger
                   LANGUAGE plpgsql STRICT AS $$ BEGIN RETURN; END $$;
                 RESET check_function_bodies",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "CREATE OR REPLACE FUNCTION handlers.changed() RETURNS handlers.event_trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN 'after'::handlers.event_trigger; END $$;
                 DROP FUNCTION handlers.removed();
                 CREATE FUNCTION handlers.added() RETURNS pg_catalog.event_trigger
                   LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$",
                &[],
            )
            .unwrap();
        },
        |db| {
            let definitions = db
                .sql(
                    "SELECT p.oid, p.proname::text AS name, p.prorettype
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                 WHERE n.nspname = 'handlers' ORDER BY p.proname",
                    &[],
                )
                .unwrap()
                .rows;
            let values = db.sql(
                "SELECT handlers.kept('row')::text AS kept, handlers.changed()::text AS changed", &[],
            ).unwrap();
            assert_eq!(values.rows[0]["kept"], Value::Str("row".into()));
            assert_eq!(
                db.sql("SELECT handlers.row_handler()", &[])
                    .unwrap_err()
                    .sqlstate(),
                Some("0A000")
            );
            assert_eq!(
                db.sql(
                    "SELECT handlers.strict_handler(NULL::integer) IS NULL AS skipped",
                    &[]
                )
                .unwrap()
                .rows[0]["skipped"],
                Value::Bool(true)
            );
            assert_eq!(
                db.sql("SELECT handlers.strict_handler(1)", &[])
                    .unwrap_err()
                    .sqlstate(),
                Some("0A000")
            );
            (definitions, values.rows[0]["changed"].clone())
        },
    );
    assert_eq!(before.1, Value::Str("before".into()));
    assert_eq!(after.1, Value::Str("after".into()));
    for (definitions, expected) in [
        (
            before.0,
            [
                "changed",
                "kept",
                "removed",
                "row_handler",
                "strict_handler",
            ],
        ),
        (
            after.0,
            ["added", "changed", "kept", "row_handler", "strict_handler"],
        ),
    ] {
        assert_eq!(definitions.len(), expected.len());
        for (row, name) in definitions.iter().zip(expected) {
            assert_eq!(row["name"], Value::Str(name.into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_routine_types_reject_missing_default_and_original_body_references(
    #[case] provider: Provider,
) {
    for default in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let repository = repository(&directory.path().join("repository"));
        let root = capture_changed_definition(
            provider,
            &directory.path().join("source"),
            &repository,
            |definition| {
                let expression = Expr::Cast {
                    implicit: false,
                    expr: Box::new(Expr::Literal(Value::Null)),
                    ty: "enum#999999".into(),
                };
                if default {
                    definition.params[0].default = Some(expression);
                } else {
                    definition.body = FunctionBody::Statements(vec![Statement::Values {
                        rows: vec![vec![expression]],
                    }]);
                }
            },
        );
        reject(
            provider,
            &repository,
            root,
            &directory.path().join("restored"),
            match provider {
                Provider::Memory => "missing type or different type kind",
                Provider::SQLiteNative | Provider::SQLiteKeyValue | Provider::Redb => {
                    "type with OID 999999 does not exist"
                }
            },
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn routine_signatures_discard_validated_type_modifiers_on_restore(#[case] provider: Provider) {
    let (before, after) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE FUNCTION kept(v varchar(2)) RETURNS varchar(1) LANGUAGE SQL AS $$ SELECT v $$;
                 CREATE FUNCTION changed(v numeric(3,1)) RETURNS numeric(2,0) LANGUAGE SQL AS $$ SELECT v $$;
                 CREATE FUNCTION removed(v varchar(1)) RETURNS int LANGUAGE SQL AS $$ SELECT 1 $$",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "CREATE OR REPLACE FUNCTION changed(v numeric(4,2)) RETURNS numeric(3,1) LANGUAGE SQL AS $$ SELECT v + 1 $$;
                 DROP FUNCTION removed(varchar(4));
                 CREATE FUNCTION added(v varchar(2)) RETURNS int LANGUAGE SQL AS $$ SELECT 2 $$",
                &[],
            ).unwrap();
        },
        |db| {
            let result = db
                .sql(
                    "SELECT kept('abc')::text AS kept, changed(12.34)::text AS value,
                 to_regprocedure('removed(varchar(3))') IS NOT NULL AS removed,
                 to_regprocedure('added(varchar(5))') IS NOT NULL AS added",
                    &[],
                )
                .unwrap();
            let row = &result.rows[0];
            assert_eq!(row["kept"], Value::Str("abc".into()));
            (
                row["value"].clone(),
                row["removed"].clone(),
                row["added"].clone(),
            )
        },
    );
    assert_eq!(
        before,
        (
            Value::Str("12.34".into()),
            Value::Bool(true),
            Value::Bool(false)
        )
    );
    assert_eq!(
        after,
        (
            Value::Str("13.34".into()),
            Value::Bool(false),
            Value::Bool(true)
        )
    );
}

fn observations(engine: &Engine) -> String {
    let mut output = String::new();
    for sql in ["SELECT mood_read() AS v", "SELECT mood_read('busy') AS v"] {
        let result = engine.sql(sql, &[]).unwrap();
        let Value::Str(value) = &result.rows[0]["v"] else {
            panic!("text result")
        };
        output.push_str(value);
        output.push('\n');
    }
    output
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_routine_types_preserve_selected_identity_after_name_replacement(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    let (setup, _) = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/backup_routine_types_oracle.sql"
    ))
    .split_once("-- capture boundary")
    .unwrap();
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/backup_routine_types_oracle.expected.txt"
    ));
    source.sql(setup, &[]).unwrap();
    let root = capture(&source, &repository, None);
    drop(source);
    let path = directory.path().join("restored");
    let control = StorageReadControl::with_limit(32 << 20);
    let authority = Engine::new();
    let mut job = authority
        .begin_restore(
            &repository,
            root.backup(),
            destination(provider, &path),
            RestoreOptions::new(16 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    prepare(&mut job);
    let restored = job.publish().unwrap();
    drop(job);
    repository.remove_backup(root.backup(), &control).unwrap();
    assert_eq!(observations(&restored), expected);
    restored
        .sql(
            "BEGIN; ALTER TYPE retained_mood RENAME TO temporary_mood; ROLLBACK",
            &[],
        )
        .unwrap();
    assert_eq!(observations(&restored), expected);
    drop(restored);
    assert_eq!(control.memory().used(), 0);
    if !matches!(provider, Provider::Memory) {
        assert_eq!(
            observations(&provider.open(&path.join("database"))),
            expected
        );
    }
}
