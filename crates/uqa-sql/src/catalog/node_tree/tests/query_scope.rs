//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{deparse, parse};

mod range_sources;
mod ranges;
mod targets;

fn reference() -> serde_json::Value {
    serde_json::from_str(include_str!("query_scope.json")).unwrap()
}

#[test]
fn subquery_variables_require_only_their_owning_relation() {
    let reference = reference();
    for case in reference
        .as_object()
        .unwrap()
        .values()
        .filter_map(serde_json::Value::as_array)
        .flatten()
    {
        let node = parse(case["node"].as_str().unwrap()).unwrap();
        let expression = case["expression"].as_str().unwrap();
        deparse::validate_relation(&node, true)
            .unwrap_or_else(|error| panic!("{expression}: {error}"));
        let without = deparse::validate_relation(&node, false);
        if let Some(expected) = case["without_relation_error"].as_array() {
            let error = without.unwrap_err();
            assert_eq!(error.sqlstate(), expected[0].as_str(), "{expression}");
            assert_eq!(
                error.to_string(),
                expected[1].as_str().unwrap(),
                "{expression}"
            );
        } else {
            assert!(case["without_relation"].is_string(), "{expression}");
            without.unwrap_or_else(|error| panic!("{expression}: {error}"));
        }
    }
}

#[test]
fn table_free_sublinks_render_their_targets_filters_and_correlated_columns() {
    let reference = reference();
    let mut id = crate::ast::ColumnDef::nullable("id", crate::ColumnType::Integer);
    id.attribute_number = Some(1);
    let names = super::relation_scope::Names {
        relation: "entries",
        columns: &[id],
        routines: &super::Routines,
    };
    let cases = reference["table_free_queries"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let node = parse(case["node"].as_str().unwrap()).unwrap();
        for (pretty, key) in [(false, "sql"), (true, "pretty")] {
            assert_eq!(
                deparse::expression(&node, &names, pretty).unwrap(),
                case[key].as_str().unwrap(),
                "{}",
                case["expression"]
            );
        }
    }
}

#[test]
fn quantified_subqueries_render_the_selected_operators_and_outer_fields() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("query_scope/quantified.json")).unwrap();
    let mut id = crate::ast::ColumnDef::nullable("id", crate::ColumnType::Integer);
    id.attribute_number = Some(1);
    let mut label = crate::ast::ColumnDef::nullable("label", crate::ColumnType::Text);
    label.attribute_number = Some(2);
    let names = super::relation_scope::Names {
        relation: "entries",
        columns: &[id, label],
        routines: &super::Routines,
    };
    for case in fixture["membership"]
        .as_array()
        .unwrap()
        .iter()
        .chain(fixture["other_operators"].as_array().unwrap())
    {
        let field = parse(case["node"].as_str().unwrap()).unwrap();
        for (pretty, key) in [(false, "sql"), (true, "pretty")] {
            let predicate = case["expression"].as_str().unwrap();
            let rendered = deparse::expression(&field, &names, pretty)
                .unwrap_or_else(|error| panic!("{predicate}: {error}"));
            assert_eq!(rendered, case[key].as_str().unwrap(), "{predicate}");
        }
    }
}

#[test]
fn nulling_join_references_and_cursor_targets_belong_to_their_query_level() {
    let nullable = "{VAR :varno 1 :varlevelsup 0 :varnullingrels (b 3)}";
    let cursor = "{CURRENTOFEXPR :cvarno 2}";
    for reference in [nullable, cursor] {
        let root = parse(reference).unwrap();
        let error = deparse::validate_relation(&root, true).unwrap_err();
        assert_eq!(error.sqlstate(), Some("22023"));
        assert_eq!(
            error.to_string(),
            "expression contains variables of more than one relation"
        );
        let nested = parse(&format!(
            "{{SUBLINK :subselect {{QUERY :targetList ({reference})}}}}"
        ))
        .unwrap();
        deparse::validate_relation(&nested, false).unwrap();
    }
}
