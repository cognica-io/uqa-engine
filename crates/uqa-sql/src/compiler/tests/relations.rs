//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! FROM items, joins, table functions, wildcards, CTEs, and relation identities.

use super::*;

#[test]
fn lateral_range_items_retain_permission_inside_nested_join_operands() {
    for item in ["LATERAL (SELECT a.x AS y) b", "LATERAL (VALUES(a.x)) b(y)"] {
        let sql =
            format!("SELECT * FROM (VALUES(1)) a(x), {item} JOIN (VALUES(1)) c(z) ON b.y=c.z");
        let statement = first(&sql);
        let Statement::Select(select) = &statement else {
            panic!("select");
        };
        let FromClause::Join { comma, right, .. } = select.from.as_ref().unwrap() else {
            panic!("comma join");
        };
        assert!(*comma);
        let FromClause::Join { left, .. } = right.as_ref() else {
            panic!("nested join");
        };
        assert!(left.is_explicitly_lateral());
        let restored: FromClause =
            serde_json::from_value(serde_json::to_value(left).unwrap()).unwrap();
        assert!(restored.is_explicitly_lateral());
        let mut legacy = serde_json::to_value(left).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .values_mut()
            .next()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("lateral");
        let restored: FromClause = serde_json::from_value(legacy).unwrap();
        assert!(!restored.is_explicitly_lateral());
        let rendered = crate::render::statement_sql(&statement).unwrap();
        assert_eq!(rendered.matches("LATERAL").count(), 1, "{rendered}");
        let crate::plan::UnifiedPlan::Query(query) =
            crate::plan::UnifiedPlan::lower(first(&rendered))
        else {
            panic!("query");
        };
        let crate::plan::RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block");
        };
        let crate::plan::SourcePlan::Join { comma, right, .. } = block.from.as_ref().unwrap()
        else {
            panic!("join");
        };
        assert!(*comma);
        let crate::plan::SourcePlan::Join { left, .. } = right.as_ref() else {
            panic!("nested join");
        };
        assert!(left.is_explicitly_lateral());
        let restored: crate::plan::SourcePlan =
            serde_json::from_value(serde_json::to_value(left).unwrap()).unwrap();
        assert!(restored.is_explicitly_lateral());
    }
}

#[test]
fn table_range_alias_preserves_positional_column_names() {
    let Statement::Select(select) = first("SELECT t.left_id FROM source AS t(left_id, label)")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::Table {
        alias,
        column_aliases,
        ..
    }) = select.from
    else {
        panic!("expected table source");
    };
    assert_eq!(alias.as_deref(), Some("t"));
    assert_eq!(column_aliases, ["left_id", "label"]);
}

#[test]
fn rows_from_preserves_members_column_definitions_aliases_and_ordinality() {
    let Statement::Select(select) = first(
        "SELECT * FROM ROWS FROM (f(1) AS (left_id int4, left_label text), g(2)) \
         WITH ORDINALITY AS grouped(a, b, c, sequence)",
    ) else {
        panic!("expected SELECT");
    };
    let Some(FromClause::FunctionGroup {
        functions,
        alias,
        column_aliases,
        ordinality,
    }) = select.from
    else {
        panic!("expected function group");
    };
    assert_eq!(alias.as_deref(), Some("grouped"));
    assert_eq!(column_aliases, ["a", "b", "c", "sequence"]);
    assert!(ordinality);
    assert_eq!(functions.len(), 2);
    assert_eq!(functions[0].name, "f");
    assert_eq!(functions[0].output_name, "f");
    assert_eq!(functions[0].column_aliases, ["left_id", "left_label"]);
    assert_eq!(functions[0].column_types, ["int4", "text"]);
    assert_eq!(functions[0].args.len(), 1);
    assert_eq!(functions[1].name, "g");
    assert_eq!(functions[1].column_aliases.len(), 0);
    assert_eq!(functions[1].column_types.len(), 0);
}

#[test]
fn shared_column_definition_lists_follow_transform_range_function() {
    for (sql, message, hint) in [
        (
            "SELECT * FROM rf() WITH ORDINALITY AS t(a int)",
            "WITH ORDINALITY cannot be used with a column definition list",
            Some("Put the column definition list inside ROWS FROM()."),
        ),
        (
            "SELECT * FROM ROWS FROM (rf()) WITH ORDINALITY AS t(a int)",
            "WITH ORDINALITY cannot be used with a column definition list",
            Some("Put the column definition list inside ROWS FROM()."),
        ),
        (
            "SELECT * FROM unnest(ARRAY[1], ARRAY[2]) AS u(x int, y int)",
            "UNNEST() with multiple arguments cannot have a column definition list",
            Some("Use separate UNNEST() calls inside ROWS FROM(), and attach a column definition list to each one."),
        ),
        (
            "SELECT * FROM ROWS FROM (rf(), rf()) AS g(x int)",
            "ROWS FROM() with multiple functions cannot have a column definition list",
            Some("Put a separate column definition list for each function inside ROWS FROM()."),
        ),
        (
            "SELECT * FROM ROWS FROM (rf() AS (x int)) AS g(y int)",
            "multiple column definition lists are not allowed for the same function",
            None,
        ),
    ] {
        let error = crate::compile(sql).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42601"), "{sql}");
        assert_eq!(error.to_string(), message, "{sql}");
        assert_eq!(error.hint(), hint, "{sql}");
    }
    // The only function of ROWS FROM takes the list written after it, and a column declared SETOF keeps its marker for the result-class check.
    let Statement::Select(select) =
        first("SELECT * FROM ROWS FROM (rf()) AS t(a int, b setof text)")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::FunctionGroup { functions, .. }) = select.from else {
        panic!("expected function group");
    };
    assert_eq!(functions[0].column_aliases, ["a", "b"]);
    assert_eq!(
        functions[0].column_types,
        ["pg_catalog.\"int4\"", "setof text"]
    );
}

fn assert_catalog_columns(declarations: &[String], expected: &[(&str, &str)]) {
    assert_eq!(declarations.len(), expected.len());
    for (declaration, &(name, ty)) in declarations.iter().zip(expected) {
        let parsed = crate::parse_regtype_name(declaration).unwrap().unwrap();
        assert_eq!(parsed.names, ["pg_catalog", name], "{declaration}");
        assert_eq!(
            ColumnType::from_sql_name(declaration).unwrap(),
            ColumnType::from_sql_name(ty).unwrap(),
            "{declaration}"
        );
    }
}

#[test]
fn record_column_lists_retain_each_declared_array_bound() {
    for source in [
        "f() AS t(a integer[][], b app.labels[3][2])",
        "ROWS FROM (f() AS (a integer[][], b app.labels[3][2])) AS t",
    ] {
        let Statement::Select(select) = first(&format!("SELECT * FROM {source}")) else {
            panic!("expected SELECT");
        };
        let types = match select.from.unwrap() {
            FromClause::Function { column_types, .. } => column_types,
            FromClause::FunctionGroup { mut functions, .. } => functions.remove(0).column_types,
            _ => panic!("expected a function source"),
        };
        assert_eq!(types, [r#"pg_catalog."int4"[][]"#, "app.labels[][]"]);
    }
}

#[test]
fn array_cast_targets_identify_the_element_independently_of_dimensions() {
    let Statement::Select(select) =
        first("SELECT a::integer[], a::integer[][], b::app.labels[3][2] FROM t")
    else {
        panic!("expected SELECT");
    };
    let targets = select
        .projections
        .iter()
        .map(|projection| match &projection.expr {
            Expr::Cast { ty, .. } => ty.as_str(),
            _ => panic!("expected cast"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        targets,
        [
            r#"pg_catalog."int4"[]"#,
            r#"pg_catalog."int4"[]"#,
            "app.labels[]"
        ]
    );
}

#[test]
fn table_function_column_definitions_preserve_type_modifiers() {
    let Statement::Select(select) =
        first("SELECT * FROM f() AS (label varchar(8), amount numeric(10,2), labels varchar(3)[])")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::Function { column_types, .. }) = select.from else {
        panic!("expected function source");
    };
    assert_catalog_columns(
        &column_types,
        &[
            ("varchar", "varchar(8)"),
            ("numeric", "numeric(10,2)"),
            ("varchar", "varchar(3)[]"),
        ],
    );
}

#[test]
fn table_function_temporal_column_definitions_preserve_type_modifiers() {
    let Statement::Select(select) = first(
        "SELECT * FROM f() AS (created_at timestamp(3) with time zone, local_time time(3), elapsed interval hour to minute)",
    ) else {
        panic!("expected SELECT");
    };
    let Some(FromClause::Function { column_types, .. }) = select.from else {
        panic!("expected function source");
    };
    assert_catalog_columns(
        &column_types,
        &[
            ("timestamptz", "timestamptz(3)"),
            ("time", "time(3)"),
            ("interval", "interval hour to minute"),
        ],
    );
}

#[test]
fn multi_argument_from_unnest_expands_to_canonical_unary_group_members() {
    let Statement::Select(select) =
        first("SELECT * FROM unnest(ARRAY[1, 2], ARRAY['a']) AS expanded(left_value, right_value)")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::FunctionGroup {
        functions,
        alias,
        column_aliases,
        ordinality,
    }) = select.from
    else {
        panic!("expected expanded function group");
    };
    assert_eq!(alias.as_deref(), Some("expanded"));
    assert_eq!(column_aliases, ["left_value", "right_value"]);
    assert!(!ordinality);
    assert_eq!(functions.len(), 2);
    for function in &functions {
        assert_eq!(function.name, "pg_catalog.unnest");
        assert_eq!(function.output_name, "unnest");
        assert_eq!(function.args.len(), 1);
        assert_eq!(function.column_aliases.len(), 0);
        assert_eq!(function.column_types.len(), 0);
    }
}

#[test]
fn rows_from_uses_the_same_multi_argument_unnest_expansion() {
    let Statement::Select(select) =
        first("SELECT * FROM ROWS FROM (unnest(ARRAY[1], ARRAY[2]), generate_series(1, 2))")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::FunctionGroup { functions, .. }) = select.from else {
        panic!("expected function group");
    };
    assert_eq!(functions.len(), 3);
    assert_eq!(functions[0].name, "pg_catalog.unnest");
    assert_eq!(functions[1].name, "pg_catalog.unnest");
    assert_eq!(functions[2].name, "generate_series");
}

#[test]
fn unnest_expansion_respects_single_argument_and_qualified_boundaries() {
    let Statement::Select(single) = first("SELECT * FROM unnest(ARRAY[1, 2])") else {
        panic!("expected SELECT");
    };
    assert!(matches!(
        single.from,
        Some(FromClause::Function { ref name, ref args, .. })
            if name == "unnest" && args.len() == 1
    ));

    let Statement::Select(rows_from_single) =
        first("SELECT * FROM ROWS FROM (unnest(ARRAY[1, 2]))")
    else {
        panic!("expected SELECT");
    };
    assert!(matches!(
        rows_from_single.from,
        Some(FromClause::FunctionGroup { ref functions, .. })
            if matches!(functions.as_slice(), [function]
                if function.name == "unnest" && function.args.len() == 1)
    ));

    for (sql, expected_name) in [
        ("SELECT * FROM app.unnest(ARRAY[1], ARRAY[2])", "app.unnest"),
        (
            "SELECT * FROM pg_catalog.unnest(ARRAY[1], ARRAY[2])",
            "pg_catalog.unnest",
        ),
    ] {
        let Statement::Select(select) = first(sql) else {
            panic!("expected SELECT");
        };
        assert!(matches!(
            select.from,
            Some(FromClause::Function { ref name, ref args, .. })
                if name == expected_name && args.len() == 2
        ));
    }
}

#[test]
fn parenthesized_join_alias_survives_compilation() {
    let Statement::Select(select) = first(
        "SELECT j.left_id FROM ((VALUES (1)) AS l(id) JOIN (VALUES (1)) AS r(id) ON l.id = r.id) AS j(left_id, right_id)",
    ) else {
        panic!("not SELECT");
    };
    let Some(FromClause::Join {
        alias,
        column_aliases,
        ..
    }) = select.from
    else {
        panic!("not JOIN");
    };
    assert_eq!(alias.as_deref(), Some("j"));
    assert_eq!(column_aliases, ["left_id", "right_id"]);
}

#[test]
fn table_function_with_ordinality_survives_compilation() {
    let Statement::Select(select) = first(
        "SELECT * FROM pg_catalog.generate_series(1, 2) \
         WITH ORDINALITY AS g(value, sequence)",
    ) else {
        panic!("not SELECT");
    };
    let Some(FromClause::Function {
        name,
        output_name,
        alias,
        column_aliases,
        ordinality,
        ..
    }) = select.from
    else {
        panic!("not a table function");
    };
    assert_eq!(name, "pg_catalog.generate_series");
    assert_eq!(output_name, "generate_series");
    assert_eq!(alias.as_deref(), Some("g"));
    assert_eq!(column_aliases, ["value", "sequence"]);
    assert!(ordinality);
}

#[test]
fn join_using_and_natural_metadata_survive_compilation() {
    let Statement::Select(using_select) =
        first("SELECT * FROM left_table l FULL JOIN right_table r USING (id, tenant_id) AS joined")
    else {
        panic!("expected SELECT");
    };
    let Some(FromClause::Join {
        kind,
        on,
        using,
        natural,
        ..
    }) = using_select.from
    else {
        panic!("expected USING join");
    };
    assert_eq!(kind, JoinKind::Full);
    assert!(on.is_none());
    assert!(!natural);
    let using = using.expect("USING metadata");
    assert_eq!(using.columns, ["id", "tenant_id"]);
    assert_eq!(using.alias.as_deref(), Some("joined"));

    let Statement::Select(natural_select) =
        first("SELECT * FROM left_table NATURAL LEFT JOIN right_table")
    else {
        panic!("expected SELECT");
    };
    assert!(matches!(
        natural_select.from,
        Some(FromClause::Join {
            kind: JoinKind::Left,
            on: None,
            using: None,
            natural: true,
            ..
        })
    ));
}

#[test]
fn operator_join_relations_are_compiled_as_identifiers() {
    let Statement::Select(select) = first(
        "SELECT * FROM vector_similarity_join(\
             app.passages,\
             knn_match(embedding, ARRAY[1.0, 0.0], 6),\
             archive.passages,\
             knn_match(embedding, ARRAY[0.8, 0.2], 6),\
             0.8\
         ) AS pairs",
    ) else {
        panic!("not SELECT");
    };
    let Some(FromClause::Function {
        name,
        relations,
        args,
        alias,
        ..
    }) = select.from
    else {
        panic!("not a table function");
    };
    assert_eq!(name, "vector_similarity_join");
    let relations = relations.expect("operator join relations");
    assert_eq!(relations.left, "app.passages");
    assert_eq!(relations.right, "archive.passages");
    assert_eq!(args.len(), 3);
    assert_eq!(alias.as_deref(), Some("pairs"));
}

#[test]
fn operator_join_relations_reject_scalar_values() {
    for invalid in ["'passages'", "$1", "lower('passages')"] {
        for sql in [
            format!(
                "SELECT * FROM vector_similarity_join(\
                     {invalid},\
                     knn_match(embedding, ARRAY[1.0, 0.0], 6),\
                     archive,\
                     knn_match(embedding, ARRAY[0.8, 0.2], 6),\
                     0.8\
                 )"
            ),
            format!(
                "SELECT * FROM vector_similarity_join(\
                     passages,\
                     knn_match(embedding, ARRAY[1.0, 0.0], 6),\
                     {invalid},\
                     knn_match(embedding, ARRAY[0.8, 0.2], 6),\
                     0.8\
                 )"
            ),
        ] {
            let error = compile(&sql).expect_err(&sql);
            assert!(
                matches!(&error, SQLError::TypeMismatch(message) if message.contains("relation must be a table identifier")),
                "unexpected error for {sql}: {error}"
            );
        }
    }
}

#[test]
fn operator_join_rejects_the_removed_single_relation_signature() {
    let sql = "SELECT * FROM vector_similarity_join(\
                   passages,\
                   knn_match(embedding, ARRAY[1.0, 0.0], 6),\
                   knn_match(embedding, ARRAY[0.8, 0.2], 6),\
                   0.8\
               )";
    let error = compile(sql).expect_err("single-relation operator join signature must be rejected");
    assert!(
        matches!(&error, SQLError::TypeMismatch(message) if message.contains("right_relation must be a table identifier")),
        "unexpected error: {error}"
    );
}

#[test]
fn ordinary_table_function_keeps_scalar_identifier_arguments() {
    let Statement::Select(select) = first("SELECT * FROM unnest(items) AS value") else {
        panic!("not SELECT");
    };
    let Some(FromClause::Function {
        relations, args, ..
    }) = select.from
    else {
        panic!("not a table function");
    };
    assert!(relations.is_none());
    assert!(matches!(args.as_slice(), [Expr::Column(name)] if name == "items"));
}

#[test]
fn qualified_wildcard_preserves_its_structured_relation_identity() {
    let Statement::Select(select) = first("SELECT source.* FROM source") else {
        panic!("not SELECT");
    };
    assert!(matches!(
        select.projections.as_slice(),
        [Projection {
            expr: Expr::QualifiedStar(qualifier),
            alias: None,
        }] if qualifier == "source"
    ));
}

#[test]
fn cte_materialization_search_and_cycle_controls_survive_compilation() {
    let Statement::Select(not_materialized) =
        first("WITH c AS NOT MATERIALIZED (SELECT 1) SELECT * FROM c")
    else {
        panic!("expected SELECT");
    };
    assert_eq!(
        not_materialized.with[0].materialization,
        crate::ast::CTEMaterialization::NotMaterialized
    );

    let Statement::Select(search) = first(
        "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM t WHERE n < 3) \
         SEARCH DEPTH FIRST BY n SET ordering SELECT * FROM t",
    ) else {
        panic!("expected SELECT");
    };
    let search = search.with[0].search.as_ref().expect("SEARCH clause");
    assert_eq!(search.columns, ["n"]);
    assert!(!search.breadth_first);
    assert_eq!(search.sequence_column, "ordering");

    let Statement::Select(cycle) = first(
        "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM t WHERE n < 3) \
         CYCLE n SET is_cycle USING path SELECT * FROM t",
    ) else {
        panic!("expected SELECT");
    };
    let cycle = cycle.with[0].cycle.as_ref().expect("CYCLE clause");
    assert_eq!(cycle.columns, ["n"]);
    assert_eq!(cycle.mark_column, "is_cycle");
    assert_eq!(cycle.path_column, "path");
}

#[test]
fn recursive_query_top_level_ordering_and_slicing_match_postgresql_18_rejections() {
    for (sql, expected) in [
        (
            "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM t WHERE n<3 ORDER BY n) SELECT * FROM t",
            "ORDER BY in a recursive query is not implemented",
        ),
        (
            "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM t WHERE n<3 OFFSET 1) SELECT * FROM t",
            "OFFSET in a recursive query is not implemented",
        ),
        (
            "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM t WHERE n<3 FETCH FIRST 1 ROW ONLY) SELECT * FROM t",
            "LIMIT in a recursive query is not implemented",
        ),
    ] {
        let error = compile(sql).expect_err(sql);
        assert_eq!(error.sqlstate(), Some("0A000"), "{sql}: {error}");
        assert!(error.to_string().contains(expected), "{sql}: {error}");
    }
}

#[test]
fn cte_values_body_is_preserved() {
    let Statement::Select(select) =
        first("WITH rows(id, label) AS (VALUES (1, 'one'), (2, 'two')) SELECT * FROM rows")
    else {
        panic!("expected SELECT");
    };
    let cte = &select.with[0];
    assert_eq!(cte.columns, ["id", "label"]);
    assert_eq!(cte.body.query().unwrap().values.len(), 2);
    assert_eq!(cte.body.query().unwrap().projections.len(), 0);
}

#[test]
fn quoted_dots_preserve_range_var_component_boundaries() {
    let Statement::CreateTable(table) = first("CREATE TABLE \"a.b\".c (id INTEGER)") else {
        panic!("expected CREATE TABLE");
    };
    assert_eq!(table.name, "\"a.b\".c");

    let Statement::Select(select) = first("SELECT * FROM a.\"b.c\"") else {
        panic!("expected SELECT");
    };
    assert!(matches!(
        select.from,
        Some(FromClause::Table { name, .. }) if name == "a.\"b.c\""
    ));

    let Statement::AlterTable(alter) = first("ALTER TABLE \"a.b\".c RENAME TO \"d.e\"") else {
        panic!("expected ALTER TABLE");
    };
    assert!(matches!(
        alter.actions.as_slice(),
        [AlterTableAction::RenameTable { to }] if to == "\"d.e\""
    ));

    let Statement::Drop(drop) = first("DROP TABLE \"a.b\".\"d.e\"") else {
        panic!("expected DROP TABLE");
    };
    assert_eq!(drop.names, vec!["\"a.b\".\"d.e\"".to_string()]);
}

#[test]
fn drop_sequence_preserves_targets_and_behavior() {
    let Statement::Drop(drop) =
        first("DROP SEQUENCE IF EXISTS public.first_ids, \"app.data\".\"second.ids\" CASCADE")
    else {
        panic!("expected DROP SEQUENCE");
    };
    assert_eq!(drop.kind, DropKind::Sequence);
    assert_eq!(
        drop.names,
        vec![
            "public.first_ids".to_string(),
            "\"app.data\".\"second.ids\"".to_string()
        ]
    );
    assert!(drop.if_exists);
    assert!(drop.cascade);

    let error = compile("DROP SEQUENCE database.public.ids").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42601"));
}

#[test]
fn drop_index_preserves_qualified_relation_identities() {
    let Statement::Drop(drop) =
        first("DROP INDEX IF EXISTS app.shared_idx, \"archive.data\".\"second.idx\" CASCADE")
    else {
        panic!("expected DROP INDEX");
    };
    assert_eq!(drop.kind, DropKind::Index);
    assert_eq!(
        drop.names,
        vec![
            "app.shared_idx".to_string(),
            "\"archive.data\".\"second.idx\"".to_string()
        ]
    );
    assert!(drop.if_exists);
    assert!(drop.cascade);

    let error = compile("DROP INDEX database.public.idx").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42601"));
}
