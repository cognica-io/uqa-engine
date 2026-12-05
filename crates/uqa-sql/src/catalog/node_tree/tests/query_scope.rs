//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{deparse, parse};

#[test]
fn subquery_variables_require_only_their_owning_relation() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("query_scope.json")).unwrap();
    for case in reference["cases"].as_array().unwrap() {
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
