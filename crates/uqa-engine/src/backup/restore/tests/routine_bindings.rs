//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{routine_bodies, *};
use crate::tests::providers::Provider;
use uqa_sql::ast::{Expr, FunctionBody};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_triggers_return_decoded_rows_and_independent_record_copies(#[case] provider: Provider) {
    let (initial, changed) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE indexed_articles (id integer, words tsvector);
                 CREATE FUNCTION keep_article() RETURNS trigger LANGUAGE plpgsql AS $$
                 DECLARE result record;
                 BEGIN
                     IF TG_OP = 'UPDATE' THEN result := NEW; RETURN result; END IF;
                     RETURN NEW;
                 END $$;
                 CREATE TRIGGER keep_article BEFORE INSERT OR UPDATE ON indexed_articles
                 FOR EACH ROW EXECUTE FUNCTION keep_article();
                 CREATE VIEW article_words AS SELECT a.id, a.words FROM indexed_articles a
                 CROSS JOIN (VALUES (1 / 0)) AS unused(x);
                 INSERT INTO indexed_articles VALUES (1, 'cat:1 dogs:2'), (2, 'old:3')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE indexed_articles SET words = 'new:4' WHERE id = 1;
                    DELETE FROM indexed_articles WHERE id = 2;
                    INSERT INTO indexed_articles VALUES (3, 'added:5')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("BEGIN", &[]).unwrap();
            let rows = db
                .sql(
                    "UPDATE indexed_articles SET id = id WHERE id = 1 RETURNING words::text",
                    &[],
                )
                .unwrap();
            assert_eq!(rows.affected_rows, 1);
            db.sql("ROLLBACK", &[]).unwrap();
            db.sql("SELECT words::text FROM article_words ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| row["words"].clone())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            Value::Str("'cat':1 'dogs':2".into()),
            Value::Str("'old':3".into())
        ]
    );
    assert_eq!(
        changed,
        [Value::Str("'new':4".into()), Value::Str("'added':5".into())]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_trigger_uses_its_arguments_and_returns_named_composites(#[case] provider: Provider) {
    let (initial, changed) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE entries (id integer, label text);
                 CREATE TYPE result_row AS (removed boolean, number integer, description text);
                 ALTER TYPE result_row DROP ATTRIBUTE removed;
                 CREATE FUNCTION build_entry() RETURNS trigger LANGUAGE plpgsql AS $$
                   DECLARE result result_row;
                   BEGIN
                     IF pg_typeof(NEW) IS DISTINCT FROM 'entries'::regtype
                        OR pg_typeof(OLD) IS DISTINCT FROM 'entries'::regtype THEN
                       RAISE EXCEPTION 'unexpected trigger row types %, %', pg_typeof(NEW), pg_typeof(OLD);
                     END IF;
                     IF NEW.label = 'suppressed' THEN RETURN OLD; END IF;
                     IF NEW.label = 'formed' THEN
                       OLD.id := NEW.id;
                       OLD.label := TG_ARGV[0];
                       RETURN OLD;
                     END IF;
                     CASE TG_ARGV[0]
                       WHEN 'initial' THEN
                         result.number := NEW.id + 1;
                         BEGIN
                           RAISE EXCEPTION 'caught message';
                         EXCEPTION WHEN OTHERS THEN
                           DECLARE sqlerrm text := NEW.label;
                           BEGIN result.description := format('%s/%s', sqlerrm, pg_typeof(result.number)); END;
                         END;
                         RETURN result;
                       WHEN 'changed' THEN RETURN ROW(NEW.id + 2, upper(NEW.label))::entries;
                     END CASE;
                   END $$;
                 CREATE TRIGGER build_entry BEFORE INSERT ON entries FOR EACH ROW EXECUTE FUNCTION build_entry('initial');
                 CREATE VIEW entry_types AS SELECT format('%s/%s', VARIADIC ARRAY[pg_typeof(id), pg_typeof(label)]) AS types FROM entries;
                 INSERT INTO entries VALUES (1, 'parent'), (5, 'keep')",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DROP TRIGGER build_entry ON entries;
                 CREATE TRIGGER build_entry BEFORE INSERT ON entries FOR EACH ROW EXECUTE FUNCTION build_entry('changed');
                 DELETE FROM entries WHERE id = 2;
                 UPDATE entries SET label = 'updated' WHERE id = 6;
                 INSERT INTO entries VALUES (7, 'child')",
                &[],
            ).unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT id::text || ':' || label AS entry FROM entries ORDER BY id",
                    &[],
                )
                .unwrap();
            let types = db
                .sql("SELECT DISTINCT types FROM entry_types", &[])
                .unwrap();
            assert_eq!(
                types.value_at(0, 0),
                Some(&Value::Str("integer/text".into()))
            );
            db.sql("BEGIN", &[]).unwrap();
            let inserted = db.sql("INSERT INTO entries VALUES (20, 'probe'), (30, 'suppressed'), (40, 'formed') RETURNING id::text || ':' || label AS entry", &[]).unwrap();
            assert_eq!(inserted.affected_rows, 2);
            db.sql("ROLLBACK", &[]).unwrap();
            rows.rows
                .into_iter()
                .chain(inserted.rows)
                .map(|mut row| {
                    let Some(Value::Str(entry)) = row.remove("entry") else {
                        panic!("missing trigger row");
                    };
                    entry
                })
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            "2:parent/integer",
            "6:keep/integer",
            "21:probe/integer",
            "40:initial"
        ]
    );
    assert_eq!(changed, ["6:updated", "9:CHILD", "22:PROBE", "40:changed"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_lateral_function_group_preserves_rows_null_padding_and_ordinality(
    #[case] provider: Provider,
) {
    let (initial, changed) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE function_input(id integer PRIMARY KEY, n integer);
                 INSERT INTO function_input VALUES (1,2),(2,0),(3,NULL),(4,1);
                 CREATE VIEW function_rows AS
                 SELECT t.id,r.a,r.b,r.i FROM function_input t CROSS JOIN LATERAL
                 ROWS FROM (generate_series(1,t.n),unnest(ARRAY[t.id,NULL::integer]))
                 WITH ORDINALITY AS r(a,b,i)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DELETE FROM function_input WHERE id=1;
                 UPDATE function_input SET n=3 WHERE id=4;
                 INSERT INTO function_input VALUES (5,1)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let sql = "SELECT ROW(id,a,b,i)::text AS entry FROM function_rows ORDER BY id,i";
            let direct = db.sql(sql, &[]).unwrap();
            let statement = db.prepare_statement(sql, &[]).unwrap();
            let prepared = db.execute_prepared_statement(&statement, &[]).unwrap();
            db.finalize_prepared_statement(&statement);
            assert_eq!(direct.rows, prepared.rows);
            let explain = db
                .sql(
                    &format!("EXPLAIN (ANALYZE, MEMORY, FORMAT JSON) {sql}"),
                    &[],
                )
                .unwrap();
            let Some(Value::Json(document) | Value::Str(document)) = explain.value_at(0, 0) else {
                panic!("missing JSON plan")
            };
            let document: serde_json::Value = serde_json::from_str(document).unwrap();
            let memory = &document[0]["Planning"];
            assert!(
                memory["Memory Allocated"].as_u64().unwrap()
                    >= memory["Memory Used"].as_u64().unwrap()
            );
            direct
                .rows
                .into_iter()
                .map(|mut row| match row.remove("entry") {
                    Some(Value::Str(entry)) => entry,
                    other => panic!("unexpected row {other:?}"),
                })
                .collect::<Vec<_>>()
        },
    );
    // PostgreSQL 18.4 results before and after changing the input table.
    assert_eq!(
        initial,
        [
            "(1,1,1,1)",
            "(1,2,,2)",
            "(2,,2,1)",
            "(2,,,2)",
            "(3,,3,1)",
            "(3,,,2)",
            "(4,1,4,1)",
            "(4,,,2)"
        ]
    );
    assert_eq!(
        changed,
        [
            "(2,,2,1)",
            "(2,,,2)",
            "(3,,3,1)",
            "(3,,,2)",
            "(4,1,4,1)",
            "(4,2,,2)",
            "(4,3,,3)",
            "(5,1,5,1)",
            "(5,,,2)"
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_routine_bindings_reject_invalid_defaults_columns_and_results(
    #[case] provider: Provider,
) {
    for kind in ["default", "column", "result"] {
        let directory = tempfile::tempdir().unwrap();
        let repository = repository(&directory.path().join("repository"));
        let root = routine_bodies::capture_changed_definition(
            provider,
            &directory.path().join("source"),
            &repository,
            |definition| match kind {
                "default" => definition.params[0].default = Some(Expr::Literal(Value::Bool(true))),
                "column" => {
                    definition.body = FunctionBody::Statements(
                        uqa_sql::compile("SELECT missing_column").unwrap(),
                    );
                }
                "result" => {
                    definition.body =
                        FunctionBody::Statements(uqa_sql::compile("SELECT true").unwrap());
                }
                _ => unreachable!(),
            },
        );
        routine_bodies::reject(
            provider,
            &repository,
            root,
            &directory.path().join("restored"),
            match kind {
                "default" if !matches!(provider, Provider::Memory) => "routine-owned dependency bindings require an initial-open object-identity migration",
                "default" => "default",
                "column" => "missing_column",
                "result" => "return type",
                _ => unreachable!(),
            },
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_routine_bindings_preserve_defaults_renames_typed_results_and_laziness(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    let (setup, observations) = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/backup_routine_bindings_oracle.sql"
    ))
    .split_once("-- capture boundary")
    .unwrap();
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/backup_routine_bindings_oracle.expected.txt"
    ));
    source.sql(setup, &[]).unwrap();
    let definitions = source
        .durable
        .sql_user_functions
        .read()
        .iter()
        .flat_map(|(_, entries)| {
            entries
                .iter()
                .map(|routine| serde_json::to_value(&routine.def).unwrap())
        })
        .collect::<Vec<_>>();
    let root = capture(&source, &repository, None);
    drop(source);
    let path = directory.path().join("restored");
    let control = StorageReadControl::with_limit(32 << 20);
    let mut job = Engine::new()
        .begin_restore(
            &repository,
            root.backup(),
            super::providers::destination(provider, &path),
            RestoreOptions::new(16 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    prepare(&mut job);
    let restored = job.publish().unwrap();
    drop(job);
    repository
        .remove_backup(root.backup(), &StorageReadControl::with_limit(32 << 20))
        .unwrap();
    assert_eq!(
        restored
            .durable
            .sql_user_functions
            .read()
            .iter()
            .flat_map(|(_, entries)| entries
                .iter()
                .map(|routine| serde_json::to_value(&routine.def).unwrap()))
            .collect::<Vec<_>>(),
        definitions
    );
    let mut actual = String::new();
    for sql in observations.split(';').filter(|sql| !sql.trim().is_empty()) {
        let result = restored.sql(sql, &[]).unwrap();
        assert_eq!(result.rows.len(), 1, "{sql}");
        let value = result.rows[0].values().next().unwrap();
        match value {
            Value::Bool(value) => actual.push_str(if *value { "t" } else { "f" }),
            Value::Int(value) => actual.push_str(&value.to_string()),
            Value::Str(value) => actual.push_str(value),
            _ => panic!("unexpected fixture value: {value:?}"),
        }
        actual.push('\n');
    }
    assert_eq!(actual, expected);
    restored
        .sql("BEGIN; SELECT binding_update(8); ROLLBACK", &[])
        .unwrap();
    assert_eq!(
        restored
            .sql("SELECT label FROM binding_rows WHERE id=8", &[])
            .unwrap()
            .rows[0]["label"],
        Value::Str("eight".into())
    );
    drop(restored);
    assert_eq!(control.memory().used(), 0);
    if !matches!(provider, Provider::Memory) {
        let reopened = provider.open(&path.join("database"));
        assert_eq!(
            reopened
                .sql("SELECT label FROM binding_read(7)", &[])
                .unwrap()
                .rows[0]["label"],
            Value::Str("seven!".into())
        );
        assert_eq!(
            reopened
                .sql("SELECT binding_divide(2) AS n", &[])
                .unwrap()
                .rows[0]["n"],
            Value::Int(5)
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_exception_diagnostics_use_current_catalog_names(#[case] provider: Provider) {
    let (initial, changed) = providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA saved;
                CREATE TABLE saved.d (k int CONSTRAINT original_pk PRIMARY KEY);
                INSERT INTO saved.d VALUES (1);
                CREATE FUNCTION saved.conflict() RETURNS text LANGUAGE plpgsql AS $$
                DECLARE sc text; tab text; c text;
                BEGIN
                    INSERT INTO saved.d VALUES (1);
                    RETURN NULL;
                EXCEPTION WHEN unique_violation THEN
                    GET STACKED DIAGNOSTICS sc=SCHEMA_NAME, tab=TABLE_NAME, c=CONSTRAINT_NAME;
                    RETURN sc||'.'||tab||'.'||c;
                END $$;
                CREATE FUNCTION saved.report() RETURNS void LANGUAGE plpgsql AS $$
                BEGIN RAISE USING TABLE='first'; END$$;
                CREATE FUNCTION saved.message_length(t text) RETURNS integer LANGUAGE sql AS 'SELECT length(t)';
                CREATE CAST (text AS integer) WITH FUNCTION saved.message_length(text) AS ASSIGNMENT;
                CREATE FUNCTION saved.typed() RETURNS integer LANGUAGE plpgsql AS $$
                DECLARE n integer;
                BEGIN
                    RAISE EXCEPTION 'changed';
                EXCEPTION WHEN OTHERS THEN
                    GET STACKED DIAGNOSTICS n = MESSAGE_TEXT;
                    RETURN n;
                END $$;
                CREATE FUNCTION saved.old_entry() RETURNS int LANGUAGE sql AS 'SELECT 1';",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE saved.d RENAME CONSTRAINT original_pk TO changed_pk;
                CREATE OR REPLACE FUNCTION saved.report() RETURNS void LANGUAGE plpgsql AS $$
                BEGIN RAISE USING TABLE='second'; END$$;
                CREATE OR REPLACE FUNCTION saved.message_length(t text) RETURNS integer LANGUAGE sql AS 'SELECT length(t) + 1';
                DROP FUNCTION saved.old_entry();
                CREATE FUNCTION saved.new_entry() RETURNS int LANGUAGE sql AS 'SELECT 2';",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db
                .sql("SELECT saved.conflict() AS c, saved.typed() AS n", &[])
                .unwrap();
            let error = db.sql("SELECT saved.report()", &[]).unwrap_err();
            let names=db.sql("SELECT proname::text AS n FROM pg_proc WHERE pronamespace = 'saved'::regnamespace ORDER BY 1",&[]).unwrap();
            (
                result.rows[0]["c"].clone(),
                result.rows[0]["n"].clone(),
                error.objects().unwrap().table.clone().unwrap(),
                names
                    .rows
                    .iter()
                    .map(|r| r["n"].clone())
                    .collect::<Vec<_>>(),
            )
        },
    );
    assert_eq!(
        initial,
        (
            Value::Str("saved.d.original_pk".into()),
            Value::Int(7),
            "first".into(),
            ["conflict", "message_length", "old_entry", "report", "typed"]
                .map(|s| Value::Str(s.into()))
                .to_vec()
        )
    );
    assert_eq!(
        changed,
        (
            Value::Str("saved.d.changed_pk".into()),
            Value::Int(8),
            "second".into(),
            ["conflict", "message_length", "new_entry", "report", "typed"]
                .map(|s| Value::Str(s.into()))
                .to_vec()
        )
    );
}
