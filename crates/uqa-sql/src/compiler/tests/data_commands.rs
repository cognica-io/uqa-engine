//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table/index alteration and data-command compilation.

use super::*;

#[test]
fn index_rename_preserves_qualified_names_and_optional_lookup() {
    let Statement::RenameIndex(rename) =
        first("ALTER INDEX IF EXISTS \"a.b\".idx RENAME TO \"New.Name\"")
    else {
        panic!("expected index rename");
    };
    assert_eq!(rename.name, "\"a.b\".idx");
    assert_eq!(rename.new_name, "\"New.Name\"");
    assert!(rename.if_exists);
    let Statement::RenameIndex(rename) = first("ALTER INDEX idx RENAME TO renamed") else {
        panic!("expected index rename");
    };
    assert!(!rename.if_exists);
}

#[test]
fn create_table_with_tensor_column() {
    let stmt = first("CREATE TABLE docs (id INTEGER PRIMARY KEY, chunks TENSOR(4))");
    let Statement::CreateTable(ct) = stmt else {
        panic!("not CREATE TABLE");
    };
    assert_eq!(
        crate::binding::fixture::builtin_column_type(&ct.columns[1].ty),
        ColumnType::Tensor(4)
    );
}

#[test]
fn create_index_records_access_method() {
    let stmt = first("CREATE INDEX idx_body ON docs USING gin (body)");
    let Statement::CreateIndex(ci) = stmt else {
        panic!("not CREATE INDEX");
    };
    assert_eq!(ci.table, "docs");
    assert_eq!(ci.access_method, "gin");
    assert_eq!(
        ci.columns,
        vec![crate::ast::IndexKey::Column("body".into())]
    );
}

#[test]
fn table_commands_preserve_qualified_relation_names() {
    let stmt = first("ALTER TABLE app.docs ADD COLUMN version INTEGER");
    let Statement::AlterTable(alter) = stmt else {
        panic!("not ALTER TABLE");
    };
    assert_eq!(alter.table, "app.docs");

    let stmt = first("ALTER TABLE app.docs RENAME TO archived_docs");
    let Statement::AlterTable(rename) = stmt else {
        panic!("not ALTER TABLE RENAME");
    };
    assert_eq!(rename.table, "app.docs");

    let Statement::Update(update) = first("UPDATE app.docs SET version = 2") else {
        panic!("not UPDATE");
    };
    assert_eq!(update.table, "app.docs");

    let Statement::Delete(delete) = first("DELETE FROM app.docs") else {
        panic!("not DELETE");
    };
    assert_eq!(delete.table, "app.docs");

    let Statement::Truncate {
        tables,
        restart_identity,
        ..
    } = first("TRUNCATE app.docs")
    else {
        panic!("not TRUNCATE");
    };
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].table, "app.docs");
    assert!(tables[0].include_descendants);
    assert!(!restart_identity);

    let Statement::Truncate { tables, .. } = first("TRUNCATE ONLY app.docs") else {
        panic!("not TRUNCATE ONLY");
    };
    assert!(!tables[0].include_descendants);

    let Statement::Truncate {
        restart_identity, ..
    } = first("TRUNCATE app.docs RESTART IDENTITY")
    else {
        panic!("not TRUNCATE RESTART IDENTITY");
    };
    assert!(restart_identity);

    let Statement::Insert(insert) = first("INSERT INTO app.docs (version) VALUES (1)") else {
        panic!("not INSERT");
    };
    assert_eq!(insert.table, "app.docs");
}

#[test]
fn alter_column_type_preserves_the_using_expression() {
    let Statement::AlterTable(alter) =
        first("ALTER TABLE metrics ALTER COLUMN value TYPE text USING (value + delta)::text")
    else {
        panic!("not ALTER TABLE ALTER COLUMN TYPE");
    };
    let [crate::ast::AlterTableAction::AlterColumnType {
        name, ty, using, ..
    }] = alter.actions.as_slice()
    else {
        panic!("not ALTER COLUMN TYPE");
    };
    assert_eq!(name, "value");
    assert!(matches!(ty, ColumnType::Named(_)));
    assert_eq!(
        crate::type_resolution::resolve_alter_column_type(&crate::binding::fixture::NoRoutines, ty)
            .unwrap(),
        ColumnType::Text
    );
    assert!(matches!(using, Some(Expr::Cast { ty, .. }) if ty == "text"));
}

#[test]
fn insert_with_array_literal() {
    let stmt = first(
        "INSERT INTO docs (id, title, embedding) VALUES \
         (1, 'rust language', ARRAY[0.1, 0.2, 0.3])",
    );
    let Statement::Insert(i) = stmt else {
        panic!("not INSERT");
    };
    assert_eq!(i.table, "docs");
    assert_eq!(
        i.columns,
        vec!["id".into(), "title".into(), "embedding".into()]
    );
    assert_eq!(i.rows.len(), 1);
    assert_eq!(i.rows[0].len(), 3);
    match &i.rows[0][2] {
        Expr::Array(v) => assert_eq!(v.len(), 3),
        other => panic!("expected Array, got {other:?}"),
    }
}

#[test]
fn insert_default_values_preserves_one_input_row() {
    let Statement::Insert(insert) = first("INSERT INTO docs DEFAULT VALUES RETURNING id") else {
        panic!("not INSERT");
    };
    assert_eq!(insert.columns.len(), 0);
    assert_eq!(insert.rows, vec![Vec::new()]);
    assert!(insert.select_source.is_none());
    assert_eq!(insert.returning.len(), 1);
}

#[test]
fn overriding_clauses_compile_and_render_for_inserts_and_merge_inserts() {
    use crate::ast::{MergeWhen, OverridingKind};
    for (sql, expected) in [
        ("INSERT INTO t (id, v) VALUES (1, 2)", None),
        (
            "INSERT INTO t (id, v) OVERRIDING SYSTEM VALUE VALUES (1, 2)",
            Some(OverridingKind::SystemValue),
        ),
        (
            "INSERT INTO t (id, v) OVERRIDING USER VALUE SELECT 1, 2",
            Some(OverridingKind::UserValue),
        ),
    ] {
        let statement = first(sql);
        let Statement::Insert(insert) = &statement else {
            panic!("not INSERT: {sql}");
        };
        assert_eq!(insert.overriding, expected, "{sql}");
        let rendered = crate::render::statement_sql(&statement).unwrap();
        let Statement::Insert(reparsed) = first(&rendered) else {
            panic!("not INSERT: {rendered}");
        };
        assert_eq!(reparsed.overriding, expected, "{rendered}");
    }
    let statement = first(
        "MERGE INTO t USING s ON t.id = s.id
         WHEN NOT MATCHED THEN INSERT (id, v) OVERRIDING SYSTEM VALUE VALUES (s.id, s.v)",
    );
    let rendered = crate::render::statement_sql(&statement).unwrap();
    for merge in [statement, first(&rendered)] {
        let Statement::Merge(merge) = merge else {
            panic!("not MERGE: {rendered}");
        };
        assert!(
            matches!(
                merge.when_clauses.as_slice(),
                [MergeWhen::InsertNotMatched {
                    overriding: Some(OverridingKind::SystemValue),
                    ..
                }]
            ),
            "{rendered}"
        );
    }
}

#[test]
fn insert_set_operation_is_compiled_as_one_select_source() {
    let Statement::Insert(insert) =
        first("INSERT INTO dst SELECT id FROM lhs UNION ALL SELECT id FROM rhs LIMIT 2 OFFSET 1")
    else {
        panic!("not INSERT");
    };
    assert_eq!(insert.rows.len(), 0);
    let source = insert
        .select_source
        .expect("INSERT must retain its SELECT source");
    let set_op = source
        .set_op
        .as_ref()
        .expect("INSERT source must retain its set operation");
    assert_eq!(set_op.kind, crate::ast::SetOpKind::Union);
    assert!(set_op.all);
    assert!(set_op.combined_limit.is_some());
    assert!(set_op.combined_offset.is_some());
}

#[test]
fn merge_not_matched_by_source_preserves_all_actions() {
    let Statement::Merge(merge) = first(
        "MERGE INTO target USING source ON target.id = source.id \
         WHEN NOT MATCHED BY SOURCE AND target.retired THEN UPDATE SET value = value + 1 \
         WHEN NOT MATCHED BY SOURCE AND target.expired THEN DELETE \
         WHEN NOT MATCHED BY SOURCE THEN DO NOTHING",
    ) else {
        panic!("expected MERGE");
    };

    assert!(matches!(
        merge.when_clauses.as_slice(),
        [
            crate::ast::MergeWhen::UpdateNotMatchedBySource { .. },
            crate::ast::MergeWhen::DeleteNotMatchedBySource { .. },
            crate::ast::MergeWhen::NothingNotMatchedBySource { .. }
        ]
    ));
}

#[test]
fn merge_preserves_only_target_scope() {
    let Statement::Merge(merge) = first(
        "MERGE INTO ONLY target USING source ON target.id = source.id \
         WHEN MATCHED THEN DO NOTHING",
    ) else {
        panic!("expected MERGE");
    };
    assert!(!merge.include_descendants);

    let Statement::Merge(merge) = first(
        "MERGE INTO target USING source ON target.id = source.id \
         WHEN MATCHED THEN DO NOTHING",
    ) else {
        panic!("expected MERGE");
    };
    assert!(merge.include_descendants);
}

#[test]
fn merge_rejects_a_clause_after_an_unconditional_clause_of_the_same_kind() {
    let error = compile(
        "MERGE INTO target USING source ON target.id = source.id \
         WHEN NOT MATCHED BY SOURCE THEN DO NOTHING \
         WHEN MATCHED THEN DO NOTHING \
         WHEN NOT MATCHED BY SOURCE AND target.retired THEN DELETE",
    )
    .unwrap_err();

    assert_eq!(error.sqlstate(), Some("42601"));
    assert!(error.to_string().contains("unreachable WHEN clause"));
}

#[test]
fn merge_action_syntax_retains_identity_without_binding_ordinary_calls() {
    let statement = first(
        r#"MERGE INTO target USING source ON target.id = source.id
           WHEN MATCHED THEN DELETE
           RETURNING merge_action(), "merge_action"(), app.merge_action()"#,
    );
    let Statement::Merge(merge) = &statement else {
        panic!("expected MERGE");
    };
    let Expr::Func {
        binding: Some(binding),
        args,
        ..
    } = &merge.returning[0].expr
    else {
        panic!("MERGE_ACTION syntax must retain its parser-selected identity");
    };
    assert!(binding.builtin);
    assert_eq!(
        binding.dispatch,
        Some(crate::ast::FunctionDispatch::MergeAction)
    );
    assert!(binding.object_id.is_none());
    assert_eq!(binding.name.as_ref(), "merge_action");
    assert!(binding.argument_types.is_empty());
    assert!(args.is_empty());
    for (projection, expected_name) in merge.returning[1..]
        .iter()
        .zip(["\"merge_action\"", "app.merge_action"])
    {
        assert!(
            matches!(&projection.expr, Expr::Func { name, binding: None, .. } if name == expected_name)
        );
    }

    let serialized = serde_json::to_value(&statement).unwrap();
    let mut restored: Statement = serde_json::from_value(serialized.clone()).unwrap();
    assert!(!restored.upgrade_legacy_serialized_dispatches());
    let Statement::Merge(merge) = &mut restored else {
        unreachable!();
    };
    let Expr::Func { binding, .. } = &mut merge.returning[0].expr else {
        unreachable!();
    };
    *binding = None;
    let mut legacy: Statement =
        serde_json::from_value(serde_json::to_value(restored).unwrap()).unwrap();
    assert!(legacy.upgrade_legacy_serialized_dispatches());
    assert!(!legacy.upgrade_legacy_serialized_dispatches());
    assert_eq!(serde_json::to_value(legacy).unwrap(), serialized);
}

#[test]
fn mutation_source_lists_preserve_every_input_and_lateral_marker() {
    fn canonical_cross_join(source: &mut FromClause) {
        if let FromClause::Join {
            comma, left, right, ..
        } = source
        {
            *comma = false;
            canonical_cross_join(left);
            canonical_cross_join(right);
        }
    }
    for (listed, explicit) in [
        ("src_one AS a", "src_one AS a"),
        (
            "src_one AS a, src_two AS b",
            "src_one AS a CROSS JOIN src_two AS b",
        ),
        (
            "src_one AS a, src_two AS b, src_three AS c",
            "src_one AS a CROSS JOIN src_two AS b CROSS JOIN src_three AS c",
        ),
        (
            "src_one AS a, src_two AS b JOIN src_three AS c ON b.y = c.z",
            "src_one AS a CROSS JOIN (src_two AS b JOIN src_three AS c ON b.y = c.z)",
        ),
        (
            "src_one AS a, LATERAL (SELECT a.x + 1 AS y) AS b",
            "src_one AS a CROSS JOIN LATERAL (SELECT a.x + 1 AS y) AS b",
        ),
    ] {
        let Statement::Select(mut expected) = first(&format!("SELECT 1 FROM {explicit}")) else {
            panic!("expected SELECT");
        };
        canonical_cross_join(expected.from.as_mut().expect("source"));
        let Statement::Update(mut update) =
            first(&format!("UPDATE target_rows SET value=99 FROM {listed}"))
        else {
            panic!("expected UPDATE");
        };
        let Statement::Delete(mut delete) =
            first(&format!("DELETE FROM target_rows USING {listed}"))
        else {
            panic!("expected DELETE");
        };
        let Statement::Select(listed_select) = first(&format!("SELECT 1 FROM {listed}")) else {
            panic!("listed SELECT");
        };
        assert_eq!(update.from, listed_select.from, "UPDATE preserves {listed}");
        assert_eq!(
            delete.using, listed_select.from,
            "DELETE preserves {listed}"
        );
        canonical_cross_join(update.from.as_mut().expect("source"));
        canonical_cross_join(delete.using.as_mut().expect("source"));
        assert_eq!(update.from, expected.from, "UPDATE {listed}");
        assert_eq!(delete.using, expected.from, "DELETE {listed}");
    }
    let Statement::Update(update) = first("UPDATE target_rows SET value=99") else {
        panic!("expected UPDATE");
    };
    let Statement::Delete(delete) = first("DELETE FROM target_rows") else {
        panic!("expected DELETE");
    };
    assert!(update.from.is_none());
    assert!(delete.using.is_none());
}
