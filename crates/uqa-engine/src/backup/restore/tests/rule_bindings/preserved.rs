//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn verify_dependencies(engine: &Engine) {
    let rules = engine.durable.rules.read();
    let mut observations = Vec::new();
    for (_, entries) in rules.iter() {
        for rule in entries.values() {
            let dependencies = rule.dependencies.as_ref().unwrap();
            for column in &dependencies.columns {
                observations.push(format!(
                    "column:{}:{}.{}",
                    rule.definition.name, column.relation.name, column.column
                ));
            }
            for routine in &dependencies.routines {
                observations.push(format!(
                    "routine:{}:{}({})",
                    rule.definition.name,
                    routine
                        .name
                        .strip_prefix("public.")
                        .unwrap_or(&routine.name),
                    routine.argument_types.join(", ")
                ));
            }
        }
    }
    observations.sort();
    assert_eq!(
        observations.join("\n"),
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/backup_rule_dependencies_oracle.expected.txt"
        ))
        .trim()
    );
}

fn definitions(engine: &Engine, process_local: bool) -> serde_json::Value {
    let rules = engine.durable.rules.read();
    serde_json::to_value(
        rules
            .iter()
            .map(|(owner, entries)| {
                (
                    owner,
                    entries
                        .values()
                        .map(|rule| {
                            let mut value = serde_json::to_value(rule).unwrap();
                            if process_local {
                                // Ordinary persistent open reallocates process-local row identities together with every reference.
                                let binding = &value["condition_binding"];
                                let old = binding["old_relation"].clone();
                                let new = binding["new_relation"].clone();
                                if !old.is_null() && !new.is_null() {
                                    assert_ne!(old, new);
                                }
                                row_names(&mut value["condition_plan"], &old, &new);
                                if !old.is_null() {
                                    value["condition_binding"]["old_relation"] = "OLD".into();
                                }
                                if !new.is_null() {
                                    value["condition_binding"]["new_relation"] = "NEW".into();
                                }
                            }
                            value
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

fn row_names(value: &mut serde_json::Value, old: &serde_json::Value, new: &serde_json::Value) {
    if let Some(reference) = value.get_mut("InternalColumn") {
        let relation = &mut reference["relation"];
        *relation = if !old.is_null() && relation == old {
            "OLD".into()
        } else if !new.is_null() && relation == new {
            "NEW".into()
        } else {
            panic!("unowned captured reference: {relation}");
        };
        return;
    }
    match value {
        serde_json::Value::Array(values) => values
            .iter_mut()
            .for_each(|value| row_names(value, old, new)),
        serde_json::Value::Object(values) => values
            .values_mut()
            .for_each(|value| row_names(value, old, new)),
        _ => (),
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_rule_bindings_preserve_correlated_rows_and_live_column_layout(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    let (setup, exercise) = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/backup_rule_bindings_oracle.sql"
    ))
    .split_once("-- capture boundary")
    .unwrap();
    source.sql(setup, &[]).unwrap();
    verify_dependencies(&source);
    let process_local = !matches!(provider, Provider::Memory);
    let expected = definitions(&source, process_local);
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
    verify_dependencies(&restored);
    assert_eq!(definitions(&restored, process_local), expected);
    drop(job);
    repository
        .remove_backup(root.backup(), &StorageReadControl::with_limit(32 << 20))
        .unwrap();
    {
        let output = restored.sql(exercise, &[]).unwrap();
        let Value::Str(observations) = &output.rows[0]["observations"] else {
            panic!("rule observations");
        };
        assert_eq!(
            observations.trim(),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/parity/pg18/backup_rule_bindings_oracle.expected.txt"
            ))
            .trim()
        );
    }
    restored
        .sql("BEGIN; UPDATE items SET value=99; ROLLBACK", &[])
        .unwrap();
    assert_eq!(
        restored
            .sql("SELECT value FROM items WHERE item_id=2", &[])
            .unwrap()
            .rows[0]["value"],
        Value::Int(21)
    );
    assert_eq!(definitions(&restored, process_local), expected);
    let rows = restored
        .sql("SELECT entry FROM rule_log ORDER BY entry", &[])
        .unwrap()
        .rows;
    drop(restored);
    assert_eq!(control.memory().used(), 0);
    if !matches!(provider, Provider::Memory) {
        let reopened = provider.open(&path.join("database"));
        verify_dependencies(&reopened);
        assert_eq!(definitions(&reopened, process_local), expected);
        assert_eq!(
            reopened
                .sql("SELECT entry FROM rule_log ORDER BY entry", &[])
                .unwrap()
                .rows,
            rows
        );
        reopened
            .sql("UPDATE items SET value=value+1 WHERE item_id=2", &[])
            .unwrap();
        assert_eq!(
            reopened
                .sql(
                    "SELECT count(*) AS n FROM rule_log WHERE entry='change:21:22'",
                    &[]
                )
                .unwrap()
                .rows[0]["n"],
            Value::Int(1)
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn incremental_rule_actions_retain_their_own_system_column_namespace(#[case] provider: Provider) {
    let (initial, changed) = super::super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE target(id integer);
                 CREATE TABLE feed(label text);
                 CREATE TABLE rule_log(entry text);
                 INSERT INTO target VALUES (7);
                 INSERT INTO feed VALUES ('keep'), ('remove');
                 CREATE RULE report AS ON UPDATE TO target DO ALSO
                     INSERT INTO rule_log SELECT tableoid::regclass::text || ':' || label FROM feed",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DELETE FROM feed WHERE label='remove';
                 INSERT INTO feed VALUES ('added');
                 DROP RULE report ON target;
                 CREATE RULE revised AS ON UPDATE TO target DO ALSO
                     INSERT INTO rule_log SELECT label || ':' || tableoid::regclass::text FROM feed AS f",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "BEGIN; UPDATE target SET id=id WHERE id=7; SELECT entry FROM rule_log ORDER BY entry",
                    &[],
                )
                .unwrap()
                .rows;
            db.sql("ROLLBACK", &[]).unwrap();
            rows.into_iter()
                .map(|row| row["entry"].clone())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            Value::Str("feed:keep".into()),
            Value::Str("feed:remove".into())
        ]
    );
    assert_eq!(
        changed,
        [
            Value::Str("added:feed".into()),
            Value::Str("keep:feed".into())
        ]
    );
}
