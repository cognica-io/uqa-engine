//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `MERGE` statement: UPDATE / DELETE / INSERT branches based on
//! match condition.

use uqa_core::Value;
use uqa_engine::Engine;

fn setup() -> Engine {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE inventory (id INTEGER PRIMARY KEY, qty INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO inventory (id, qty) VALUES (1, 10), (2, 20)",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE deltas (id INTEGER PRIMARY KEY, change INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO deltas (id, change) VALUES (1, 5), (3, 7)", &[])
        .unwrap();
    eng
}

#[test]
fn merge_action_syntax_is_distinct_from_ordinary_routines() {
    let eng = setup();
    eng.sql(
        "CREATE FUNCTION public.\"merge_action\"() RETURNS text
         LANGUAGE sql IMMUTABLE RETURN 'ordinary'::text",
        &[],
    )
    .unwrap();
    let result = eng
        .sql(
            "MERGE INTO inventory t USING deltas d ON t.id = d.id
             WHEN MATCHED THEN UPDATE SET qty = t.qty + d.change
             WHEN NOT MATCHED THEN INSERT VALUES (d.id, d.change)
             RETURNING merge_action() AS action,
                       \"merge_action\"() AS quoted,
                       public.merge_action() AS qualified",
            &[],
        )
        .unwrap();
    assert_eq!(result.affected_rows, 2);
    assert_eq!(result.rows.len(), 2);
    for row in &result.rows {
        assert_eq!(row["quoted"], Value::Str("ordinary".into()));
        assert_eq!(row["qualified"], Value::Str("ordinary".into()));
    }
    for action in ["INSERT", "UPDATE"] {
        assert!(result
            .rows
            .iter()
            .any(|row| row["action"] == Value::Str(action.into())));
    }
}

#[test]
fn merge_updates_matched_inserts_unmatched() {
    let eng = setup();
    let r = eng
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id \
             WHEN MATCHED THEN UPDATE SET qty = qty + change \
             WHEN NOT MATCHED THEN INSERT (id, qty) VALUES (d.id, d.change)",
            &[],
        )
        .unwrap();
    assert_eq!(r.affected_rows, 2);
    let inv1 = eng
        .get_document("inventory", 1)
        .unwrap()
        .expect("inventory row 1");
    assert_eq!(inv1.get("qty"), Some(&Value::Int(15)));
    let inv2 = eng
        .get_document("inventory", 2)
        .unwrap()
        .expect("inventory row 2");
    assert_eq!(inv2.get("qty"), Some(&Value::Int(20)));
    let inv3 = eng
        .get_document("inventory", 3)
        .unwrap()
        .expect("inventory row 3");
    assert_eq!(inv3.get("qty"), Some(&Value::Int(7)));
}

#[test]
fn merge_returning_exposes_postgresql_18_row_images() {
    let eng = setup();
    let result = eng
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id \
             WHEN MATCHED THEN UPDATE SET qty = qty + change \
             WHEN NOT MATCHED THEN INSERT (id, qty) VALUES (d.id, d.change) \
             RETURNING merge_action() AS action, old.qty AS old_qty, new.qty AS new_qty",
            &[],
        )
        .unwrap();

    let update = result
        .rows
        .iter()
        .find(|row| row.get("action") == Some(&Value::Str("UPDATE".into())))
        .expect("MERGE UPDATE result");
    assert_eq!(update.get("old_qty"), Some(&Value::Int(10)));
    assert_eq!(update.get("new_qty"), Some(&Value::Int(15)));

    let insert = result
        .rows
        .iter()
        .find(|row| row.get("action") == Some(&Value::Str("INSERT".into())))
        .expect("MERGE INSERT result");
    assert_eq!(insert.get("old_qty"), Some(&Value::Null));
    assert_eq!(insert.get("new_qty"), Some(&Value::Int(7)));
}

#[test]
fn merge_action_does_not_collide_with_user_column_name() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE merge_named_target (id INTEGER PRIMARY KEY, _merge_action TEXT)",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE merge_named_source (id INTEGER PRIMARY KEY, _merge_action TEXT)",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO merge_named_target VALUES (1, 'target-before')",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO merge_named_source VALUES (1, 'source-value')",
        &[],
    )
    .unwrap();

    let result = eng
        .sql(
            "MERGE INTO merge_named_target AS target
             USING merge_named_source AS source ON target.id = source.id
             WHEN MATCHED THEN UPDATE SET _merge_action = source._merge_action
             RETURNING merge_action() AS action,
                       source._merge_action AS source_value,
                       target._merge_action AS target_value",
            &[],
        )
        .unwrap();

    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["action"], Value::Str("UPDATE".into()));
    assert_eq!(
        result.rows[0]["source_value"],
        Value::Str("source-value".into())
    );
    assert_eq!(
        result.rows[0]["target_value"],
        Value::Str("source-value".into())
    );
}

#[test]
fn merge_when_matched_delete() {
    let eng = setup();
    let r = eng
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id \
             WHEN MATCHED THEN DELETE",
            &[],
        )
        .unwrap();
    assert_eq!(r.affected_rows, 1);
    assert!(eng.get_document("inventory", 1).unwrap().is_none());
    assert!(eng.get_document("inventory", 2).unwrap().is_some());
}

#[test]
fn merge_update_and_insert_enforce_composite_unique_keys() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (
            id INTEGER PRIMARY KEY,
            tenant TEXT,
            slug TEXT,
            UNIQUE (tenant, slug)
        )",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO target (id, tenant, slug) VALUES
            (1, 'a', 'one'), (2, 'a', 'two')",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE source (id INTEGER PRIMARY KEY, tenant TEXT, slug TEXT)",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO source (id, tenant, slug) VALUES (2, 'a', 'one')",
        &[],
    )
    .unwrap();

    let update_error = eng
        .sql(
            "MERGE INTO target AS t USING source AS s ON t.id = s.id
             WHEN MATCHED THEN UPDATE SET tenant = s.tenant, slug = s.slug",
            &[],
        )
        .unwrap_err();
    assert!(update_error
        .to_string()
        .to_ascii_lowercase()
        .contains("unique"));

    eng.sql("DELETE FROM source", &[]).unwrap();
    eng.sql(
        "INSERT INTO source (id, tenant, slug) VALUES (3, 'a', 'one')",
        &[],
    )
    .unwrap();
    let insert_error = eng
        .sql(
            "MERGE INTO target AS t USING source AS s ON t.id = s.id
             WHEN NOT MATCHED THEN INSERT (id, tenant, slug)
             VALUES (s.id, s.tenant, s.slug)",
            &[],
        )
        .unwrap_err();
    assert!(insert_error
        .to_string()
        .to_ascii_lowercase()
        .contains("unique"));
}

#[test]
fn merge_insert_resolves_integer_primary_key_defaults_before_document_identity() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (
            id INTEGER PRIMARY KEY DEFAULT 11,
            payload TEXT
        )",
        &[],
    )
    .unwrap();
    eng.sql("CREATE TABLE source (payload TEXT)", &[]).unwrap();
    eng.sql("INSERT INTO source (payload) VALUES ('merged')", &[])
        .unwrap();

    eng.sql(
        "MERGE INTO target AS t USING source AS s ON FALSE
         WHEN NOT MATCHED THEN INSERT (payload) VALUES (s.payload)",
        &[],
    )
    .unwrap();

    assert_eq!(
        eng.get_document("target", 11)
            .unwrap()
            .expect("MERGE DEFAULT primary key must address the inserted document")["payload"],
        Value::Str("merged".into())
    );
}

#[test]
fn merge_rejects_unknown_target_columns_before_executing_a_branch() {
    let eng = setup();
    for sql in [
        "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id
         WHEN MATCHED THEN UPDATE SET misspelled = d.change",
        "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id
         WHEN NOT MATCHED THEN INSERT (id, misspelled) VALUES (d.id, d.change)",
    ] {
        let error = eng.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42703"), "{sql}: {error}");
        assert_eq!(
            error.to_string(),
            "column \"misspelled\" of relation \"inventory\" does not exist",
            "{sql}"
        );
    }

    assert_eq!(
        eng.get_document("inventory", 1).unwrap().unwrap()["qty"],
        Value::Int(10)
    );
    assert!(eng.get_document("inventory", 3).unwrap().is_none());
}

#[test]
fn merge_not_matched_by_source_orders_actions_and_returns_all_row_images() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (id INTEGER PRIMARY KEY, val INTEGER, note TEXT)",
        &[],
    )
    .unwrap();
    eng.sql(
        "INSERT INTO target VALUES (1, 10, 'matched'), (2, 20, 'keep'), (3, 30, 'remove')",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE source (id INTEGER PRIMARY KEY, delta INTEGER, marker TEXT)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO source VALUES (1, 5, 'm'), (4, 40, 'new')", &[])
        .unwrap();

    let result = eng
        .sql(
            "MERGE INTO target AS t USING source AS s ON t.id = s.id
             WHEN NOT MATCHED BY SOURCE AND t.id = 2 THEN UPDATE SET val = t.val + 1, note = 'source-missing-updated'
             WHEN MATCHED THEN UPDATE SET val = t.val + s.delta, note = s.marker
             WHEN NOT MATCHED BY TARGET THEN INSERT (id, val, note) VALUES (s.id, s.delta, s.marker)
             WHEN NOT MATCHED BY SOURCE THEN DELETE
             RETURNING WITH (OLD AS before, NEW AS after)
             merge_action() AS action, s.id AS source_id,
             before.id AS old_id, before.val AS old_val, before.note AS old_note,
             after.id AS new_id, after.val AS new_val, after.note AS new_note,
             t.id AS target_id, t.val AS target_val",
            &[],
        )
        .unwrap();

    assert_eq!(result.affected_rows, 4);
    let row = |action: &str, id: i64| {
        result
            .rows
            .iter()
            .find(|row| {
                row.get("action") == Some(&Value::Str(action.into()))
                    && (row.get("old_id") == Some(&Value::Int(id))
                        || row.get("new_id") == Some(&Value::Int(id)))
            })
            .unwrap_or_else(|| panic!("missing {action} row for id {id}: {result:?}"))
    };
    let matched = row("UPDATE", 1);
    assert_eq!(matched.get("source_id"), Some(&Value::Int(1)));
    assert_eq!(matched.get("old_val"), Some(&Value::Int(10)));
    assert_eq!(matched.get("new_val"), Some(&Value::Int(15)));
    let source_missing_update = row("UPDATE", 2);
    assert_eq!(source_missing_update.get("source_id"), Some(&Value::Null));
    assert_eq!(source_missing_update.get("old_val"), Some(&Value::Int(20)));
    assert_eq!(source_missing_update.get("new_val"), Some(&Value::Int(21)));
    let source_missing_delete = row("DELETE", 3);
    assert_eq!(source_missing_delete.get("source_id"), Some(&Value::Null));
    assert_eq!(source_missing_delete.get("old_val"), Some(&Value::Int(30)));
    assert_eq!(source_missing_delete.get("new_id"), Some(&Value::Null));
    assert_eq!(source_missing_delete.get("target_id"), Some(&Value::Int(3)));
    let inserted = row("INSERT", 4);
    assert_eq!(inserted.get("source_id"), Some(&Value::Int(4)));
    assert_eq!(inserted.get("old_id"), Some(&Value::Null));
    assert_eq!(inserted.get("new_val"), Some(&Value::Int(40)));
}

#[test]
fn merge_do_nothing_actions_return_no_rows_and_do_not_count() {
    let eng = setup();
    let result = eng
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id
             WHEN MATCHED THEN DO NOTHING
             WHEN NOT MATCHED BY SOURCE THEN DO NOTHING
             WHEN NOT MATCHED BY TARGET THEN DO NOTHING
             RETURNING WITH (OLD AS before, NEW AS after)
             merge_action() AS action, d.id AS source_id, before.id AS old_id, after.id AS new_id",
            &[],
        )
        .unwrap();
    assert_eq!(result.affected_rows, 0);
    assert_eq!(result.rows.len(), 0);
    assert_eq!(
        eng.sql("SELECT COUNT(*) AS n FROM inventory", &[])
            .unwrap()
            .rows[0]["n"],
        Value::Int(2)
    );
}

#[test]
fn merge_candidate_visibility_is_validated_before_any_candidate_matches() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (id INTEGER PRIMARY KEY, val INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE TABLE source (id INTEGER PRIMARY KEY, val INTEGER)",
        &[],
    )
    .unwrap();

    for sql in [
        "MERGE INTO target t USING source s ON t.id = s.id WHEN NOT MATCHED BY SOURCE AND s.id IS NULL THEN DELETE",
        "MERGE INTO target t USING source s ON t.id = s.id WHEN NOT MATCHED BY SOURCE THEN UPDATE SET val = s.val",
        "MERGE INTO target t USING source s ON t.id = s.id WHEN NOT MATCHED BY TARGET AND t.id IS NULL THEN DO NOTHING",
        "MERGE INTO target t USING source s ON t.id = s.id WHEN NOT MATCHED BY TARGET THEN INSERT (id, val) VALUES (t.id, t.val)",
    ] {
        let error = eng.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42P01"), "{sql}: {error}");
    }

    for sql in [
        "MERGE INTO target t USING source s ON 1 WHEN MATCHED THEN DO NOTHING",
        "MERGE INTO target t USING source s ON t.id = s.id WHEN NOT MATCHED BY SOURCE AND 1 THEN DELETE",
    ] {
        let error = eng.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42804"), "{sql}: {error}");
    }

    let full_join_error = eng
        .sql(
            "MERGE INTO target t USING source s ON t.id > s.id
             WHEN NOT MATCHED BY SOURCE THEN DELETE
             WHEN NOT MATCHED BY TARGET THEN INSERT (id, val) VALUES (s.id, s.val)",
            &[],
        )
        .unwrap_err();
    assert_eq!(full_join_error.sqlstate(), Some("0A000"));
    assert!(full_join_error.to_string().contains("FULL JOIN"));
}

#[test]
fn merge_unqualified_columns_resolve_in_the_candidate_kind_scope() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (id INTEGER PRIMARY KEY, val INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO target VALUES (1, 10), (2, 20)", &[])
        .unwrap();
    eng.sql(
        "CREATE TABLE source (id INTEGER PRIMARY KEY, val INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO source VALUES (1, 5), (3, 30)", &[])
        .unwrap();

    eng.sql(
        "MERGE INTO target t USING source s ON t.id = s.id
         WHEN MATCHED THEN DO NOTHING
         WHEN NOT MATCHED BY SOURCE AND id = 2 THEN UPDATE SET val = val + 1
         WHEN NOT MATCHED BY TARGET AND id = 3 THEN INSERT (id, val) VALUES (id, val)",
        &[],
    )
    .unwrap();

    let result = eng
        .sql("SELECT id, val FROM target ORDER BY id", &[])
        .unwrap();
    assert_eq!(result.rows.len(), 3);
    assert_eq!(result.rows[1]["val"], Value::Int(21));
    assert_eq!(result.rows[2]["id"], Value::Int(3));
    assert_eq!(result.rows[2]["val"], Value::Int(30));
}

#[test]
fn merge_full_join_allows_one_source_row_to_change_multiple_targets() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (id INTEGER PRIMARY KEY, group_id INTEGER, val INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO target VALUES (1, 7, 10), (2, 7, 20)", &[])
        .unwrap();
    eng.sql(
        "CREATE TABLE source (group_id INTEGER PRIMARY KEY, delta INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO source VALUES (7, 5)", &[]).unwrap();

    let result = eng
        .sql(
            "MERGE INTO target t USING source s ON t.group_id = s.group_id
             WHEN MATCHED THEN UPDATE SET val = t.val + s.delta
             RETURNING t.id AS id, old.val AS old_val, new.val AS new_val",
            &[],
        )
        .unwrap();
    assert_eq!(result.affected_rows, 2);
    assert!(result.rows.iter().any(|row| row["id"] == Value::Int(1)
        && row["old_val"] == Value::Int(10)
        && row["new_val"] == Value::Int(15)));
    assert!(result.rows.iter().any(|row| row["id"] == Value::Int(2)
        && row["old_val"] == Value::Int(20)
        && row["new_val"] == Value::Int(25)));
}

#[test]
fn merge_rejects_two_mutations_of_one_target_atomically() {
    let eng = Engine::new();
    eng.sql(
        "CREATE TABLE target (id INTEGER PRIMARY KEY, val INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO target VALUES (1, 10)", &[]).unwrap();
    eng.sql(
        "CREATE TABLE source (sequence INTEGER PRIMARY KEY, id INTEGER, delta INTEGER)",
        &[],
    )
    .unwrap();
    eng.sql("INSERT INTO source VALUES (1, 1, 2), (2, 1, 3)", &[])
        .unwrap();

    let error = eng
        .sql(
            "MERGE INTO target t USING source s ON t.id = s.id
             WHEN MATCHED THEN UPDATE SET val = t.val + s.delta",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("21000"));
    assert!(error
        .to_string()
        .contains("cannot affect row a second time"));
    assert_eq!(
        eng.sql("SELECT val FROM target", &[]).unwrap().rows[0]["val"],
        Value::Int(10)
    );
}

#[test]
fn merge_returning_star_orders_source_columns_before_target_columns() {
    let eng = setup();
    let result = eng
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id
             WHEN MATCHED THEN UPDATE SET qty = t.qty + d.change
             WHEN NOT MATCHED BY TARGET THEN INSERT (id, qty) VALUES (d.id, d.change)
             RETURNING *",
            &[],
        )
        .unwrap();

    assert_eq!(result.columns, vec!["id", "change", "id", "qty"]);
    let positions = result
        .positional_rows
        .as_ref()
        .expect("duplicate output labels retain positions");
    assert!(positions
        .iter()
        .any(|row| row == &vec![Value::Int(1), Value::Int(5), Value::Int(1), Value::Int(15)]));
    assert!(positions
        .iter()
        .any(|row| row == &vec![Value::Int(3), Value::Int(7), Value::Int(3), Value::Int(7)]));

    let qualified = setup();
    let qualified_result = qualified
        .sql(
            "MERGE INTO inventory AS t USING deltas AS d ON t.id = d.id
             WHEN MATCHED THEN UPDATE SET qty = t.qty + d.change
             WHEN NOT MATCHED BY TARGET THEN INSERT (id, qty) VALUES (d.id, d.change)
             RETURNING WITH (OLD AS before, NEW AS after) d.*, before.*, after.*",
            &[],
        )
        .unwrap();
    assert_eq!(
        qualified_result.columns,
        vec!["id", "change", "id", "qty", "id", "qty"]
    );
    let qualified_positions = qualified_result
        .positional_rows
        .as_ref()
        .expect("qualified row-image stars retain duplicate positions");
    assert!(qualified_positions.iter().any(|row| row
        == &vec![
            Value::Int(1),
            Value::Int(5),
            Value::Int(1),
            Value::Int(10),
            Value::Int(1),
            Value::Int(15),
        ]));
    assert!(qualified_positions.iter().any(|row| row
        == &vec![
            Value::Int(3),
            Value::Int(7),
            Value::Null,
            Value::Null,
            Value::Int(3),
            Value::Int(7),
        ]));
}

#[test]
fn merge_action_context_errors_precede_execution_and_preserve_input_order() {
    let eng = Engine::new();
    eng.sql("CREATE TABLE action_target (id integer)", &[])
        .unwrap();
    eng.sql("INSERT INTO action_target VALUES (1)", &[])
        .unwrap();
    for (sql, state) in [
        ("PREPARE bad_action AS SELECT merge_action()", "42601"),
        ("CREATE TEMP VIEW bad_action_view AS SELECT merge_action()", "42601"),
        ("CREATE FUNCTION public.bad_action() RETURNS text LANGUAGE sql RETURN merge_action()", "42601"),
        ("CREATE FUNCTION public.bad_action() RETURNS text LANGUAGE sql AS 'SELECT merge_action()'", "42601"),
        ("SELECT merge_action()", "42601"),
        ("SELECT merge_action() WHERE false", "42601"),
        ("SELECT CASE WHEN false THEN merge_action() ELSE 'unused' END", "42601"),
        ("SELECT lower(merge_action())", "42601"),
        ("SELECT merge_action() FROM absent_action_relation", "42P01"),
        ("SELECT 'bad'::integer, merge_action()", "22P02"),
        ("SELECT merge_action(), 'bad'::integer", "42601"),
        ("INSERT INTO action_target VALUES (2) RETURNING merge_action()", "42601"),
        ("UPDATE action_target SET id=id RETURNING merge_action()", "42601"),
        ("DELETE FROM action_target WHERE false RETURNING merge_action()", "42601"),
        ("MERGE INTO action_target t USING (VALUES(1)) s(id) ON merge_action()='UPDATE' WHEN MATCHED THEN DO NOTHING", "42601"),
        ("MERGE INTO action_target t USING (VALUES(1)) s(id) ON t.id=s.id WHEN MATCHED AND merge_action()='UPDATE' THEN DO NOTHING", "42601"),
        ("MERGE INTO action_target t USING (VALUES(1)) s(id) ON t.id=s.id WHEN MATCHED THEN UPDATE SET id=length(merge_action())", "42601"),
        ("MERGE INTO action_target t USING (SELECT length(merge_action()) AS id) s ON t.id=s.id WHEN MATCHED THEN DO NOTHING", "42601"),
        ("SELECT pg_catalog.merge_action()", "42883"),
        ("SELECT \"merge_action\"()", "42883"),
        ("CREATE TEMP TABLE bad_action_default (v text DEFAULT merge_action())", "42601"),
        ("CREATE TEMP TABLE bad_action_check (v text CHECK(v=merge_action()))", "42601"),
    ] {
        let error = eng.sql(sql, &[]).expect_err(sql);
        assert_eq!(error.sqlstate(), Some(state), "{sql}: {error}");
        if state == "42601" {
            assert_eq!(error.to_string(), "MERGE_ACTION() can only be used in the RETURNING list of a MERGE command", "{sql}");
        }
    }
    let rows = eng.sql("SELECT id FROM action_target", &[]).unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["id"], Value::Int(1));
}

#[test]
fn merge_action_subqueries_follow_each_returned_action() {
    for prepared in [false, true] {
        let eng = setup();
        let sql = "MERGE INTO inventory t USING deltas d ON t.id=d.id
                   WHEN MATCHED THEN UPDATE SET qty=t.qty+d.change
                   WHEN NOT MATCHED THEN INSERT VALUES(d.id,d.change)
                   RETURNING t.id, merge_action() AS direct,
                     (SELECT merge_action()) AS nested,
                     (SELECT lower(merge_action()) WHERE t.id>0) AS correlated,
                     (SELECT (SELECT merge_action())) AS deep,
                     EXISTS (SELECT 1 WHERE merge_action()='INSERT') AS inserted";
        if prepared {
            eng.sql(&format!("PREPARE action_output AS {sql}"), &[])
                .unwrap();
        }
        for repeated in [false, true] {
            let result = eng
                .sql(
                    if prepared {
                        "EXECUTE action_output"
                    } else {
                        sql
                    },
                    &[],
                )
                .unwrap();
            assert_eq!(result.affected_rows, 2);
            assert_eq!(result.rows.len(), 2);
            for id in [1, 3] {
                let inserted = id == 3 && !repeated;
                let (action, lower) = if inserted {
                    ("INSERT", "insert")
                } else {
                    ("UPDATE", "update")
                };
                let row = result
                    .rows
                    .iter()
                    .find(|row| row["id"] == Value::Int(id))
                    .unwrap();
                for column in ["direct", "nested", "deep"] {
                    assert_eq!(
                        row[column],
                        Value::Str(action.into()),
                        "prepared={prepared}, repeated={repeated}, id={id}, column={column}"
                    );
                }
                assert_eq!(row["correlated"], Value::Str(lower.into()));
                assert_eq!(row["inserted"], Value::Bool(inserted));
            }
        }
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn mutation_target_visibility_matches_postgresql(
    #[case] provider: usize,
    #[values(
        include_str!("../../../tests/parity/pg18/mutation_target_visibility.expected.json"),
        include_str!("../../../tests/parity/pg18/mutation_target_aliases.expected.json")
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("targets"));
    crate::pg18_oracle::verify(&db, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn unmatched_actions_keep_qualified_targets_and_resolve_hidden_names(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("ranges"));
    for sql in [
        "CREATE TABLE public.mt(i integer)",
        "INSERT INTO mt VALUES (1)",
        "MERGE INTO public.mt USING (VALUES (2)) AS s(i) ON mt.i = s.i WHEN NOT MATCHED BY SOURCE AND public.mt.i = 1 THEN DELETE",
        "CREATE SCHEMA app",
        "CREATE TABLE app.items(i integer)",
        "CREATE TABLE public.items(i integer)",
    ] {
        db.sql(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert!(db.sql("SELECT * FROM mt", &[]).unwrap().rows.is_empty());
    for (path, visible) in [("public, app", false), ("app, public", true)] {
        db.sql(&format!("SET search_path TO {path}"), &[]).unwrap();
        for (reference, expected) in [
            ("app.items", true),
            ("public.items", false),
            ("items", visible),
        ] {
            for sql in [
            &format!("MERGE INTO mt AS d USING app.items AS s ON d.i = s.i WHEN NOT MATCHED BY SOURCE THEN UPDATE SET i = {reference}.i"),
            &format!("INSERT INTO app.items AS s VALUES ({reference}.i)"),
        ] {
            let error = db.sql(sql, &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42P01"), "{sql}");
            if expected {
                assert_eq!(error.detail(), Some("There is an entry for table \"s\", but it cannot be referenced from this part of the query."));
            } else {
                assert_eq!(error.to_string(), "missing FROM-clause entry for table \"items\"");
                assert_eq!(error.detail(), None);
            }
        }
        }
    }
}
