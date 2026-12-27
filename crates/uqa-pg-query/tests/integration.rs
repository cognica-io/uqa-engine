//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Regression tests for the pinned PostgreSQL 18 parser fixes.

#[test]
fn preserves_quoted_plpgsql_type_name_identifiers() {
    let result = pg_query::parse_plpgsql(
        r#"
        CREATE FUNCTION quoted_type_names() RETURNS void AS $$
        DECLARE
            column_value "app.dot"."typed.dot"."id.dot"%TYPE;
            row_value "app.dot"."typed.dot"%ROWTYPE;
            inherited text;
            explicit_value text COLLATE "app.dot"."Mixed.Case";
        BEGIN
            RETURN;
        END;
        $$ LANGUAGE plpgsql;
        "#,
    )
    .unwrap();

    let datums = result[0]["PLpgSQL_function"]["datums"].as_array().unwrap();
    let type_metadata = |refname: &str| {
        &datums
            .iter()
            .find(|datum| datum["PLpgSQL_var"]["refname"] == refname)
            .unwrap()["PLpgSQL_var"]["datatype"]["PLpgSQL_type"]
    };

    assert_eq!(
        type_metadata("column_value")["typname_identifiers"],
        serde_json::json!(["app.dot", "typed.dot", "id.dot"])
    );
    assert_eq!(
        type_metadata("row_value")["typname_identifiers"],
        serde_json::json!(["app.dot", "typed.dot"])
    );
    assert!(type_metadata("inherited")
        .get("collation_identifiers")
        .is_none());
    assert_eq!(
        type_metadata("explicit_value")["collation_identifiers"],
        serde_json::json!(["app.dot", "Mixed.Case"])
    );
}

#[test]
fn both_parser_paths_preserve_nested_scalar_subqueries() {
    for depth in [15, 16, 24, 64, 128] {
        let sql = format!(
            "SELECT {}parent.c0{} FROM root AS parent",
            "(SELECT ".repeat(depth),
            ")".repeat(depth)
        );
        let options = pg_query::parse_with_options(&sql, pg_query::ParseOptions::default());
        assert!(options.diagnostics.is_empty());
        for parsed in [pg_query::parse(&sql).unwrap(), options.result.unwrap()] {
            let nodes = parsed.protobuf.nodes();
            let subqueries = nodes
                .iter()
                .filter(|(node, ..)| matches!(node, pg_query::NodeRef::SubLink(_)));
            assert_eq!(subqueries.count(), depth);
            let position = nodes.iter().find_map(|(node, ..)| match node {
                pg_query::NodeRef::ColumnRef(column) => usize::try_from(column.location).ok(),
                _ => None,
            });
            assert_eq!(position, sql.find("parent.c0"));
        }
    }
}
