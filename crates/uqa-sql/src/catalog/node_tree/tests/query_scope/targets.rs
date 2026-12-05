//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::expressions::{ExpressionContext, ExpressionSchema};
use super::super::routine_calls::Calls;
use crate::{
    ast::CompositeTypeReference, schema::ColumnTypeSchema, ColumnType, RowSchema, SQLError,
    Statement,
};

fn encoded(context: &ExpressionContext<'_>, predicate: &str) -> Result<String, SQLError> {
    let Statement::Select(query) = crate::compile(&format!("SELECT {predicate}"))?.remove(0) else {
        panic!("expected SELECT");
    };
    context
        .check(&query.projections[0].expr)
        .map(|node| node.to_string())
}

#[test]
fn subquery_targets_and_outer_attributes_encode_like_postgresql() {
    let reference = super::reference();
    let targets: serde_json::Value = serde_json::from_str(include_str!("targets.json")).unwrap();
    let mut id = crate::ast::ColumnDef::nullable("id", ColumnType::Integer);
    id.attribute_number = Some(1);
    let columns = [id];
    let relation = "entries";
    let ids = targets["relation_oids"].as_array().unwrap();
    assert_eq!(reference["tables"][relation], ids[0]);
    assert_eq!(reference["row_types"][relation], ids[1]);
    let oid = |i: usize| ids[i].as_str().unwrap().parse().unwrap();
    let row = ColumnType::Composite(CompositeTypeReference {
        schema: "public".into(),
        name: relation.into(),
        relation_oid: oid(0),
        oid: oid(1),
        array_oid: oid(2),
    });
    let declared = ColumnTypeSchema::with_relation(&columns, relation, &row).unwrap();
    let physical = RowSchema::with_column_definitions(Some(relation), &columns)
        .with_relation_row_type(relation, row.clone())
        .unwrap();
    let routines = Calls::captured(&targets);
    let names = super::super::relation_scope::Names {
        relation,
        columns: &columns,
        routines: &routines,
    };
    for schema in [&declared as &dyn ExpressionSchema, &physical] {
        let context = ExpressionContext {
            schema,
            domain_value: None,
            types: Some(&routines),
            routines: &routines,
        };
        for case in reference["table_free_queries"]
            .as_array()
            .unwrap()
            .iter()
            .chain(targets["cases"].as_array().unwrap())
        {
            let predicate = case["expression"].as_str().unwrap();
            let actual =
                encoded(&context, predicate).unwrap_or_else(|error| panic!("{predicate}: {error}"));
            assert_eq!(actual, case["node"].as_str().unwrap(), "{predicate}");
            let node = super::parse(&actual).unwrap();
            for (pretty, key) in [(false, "sql"), (true, "pretty")] {
                assert_eq!(
                    super::deparse::expression(&node, &names, pretty).unwrap(),
                    case[key].as_str().unwrap(),
                    "{predicate}"
                );
            }
        }
        for case in targets["errors"].as_array().unwrap() {
            let predicate = case["expression"].as_str().unwrap();
            let error = encoded(&context, predicate).unwrap_err();
            let diagnostic = &case["diagnostic"];
            assert_eq!(
                error.sqlstate(),
                diagnostic["sqlstate"].as_str(),
                "{predicate}"
            );
            assert_eq!(
                error.to_string(),
                diagnostic["message"].as_str().unwrap(),
                "{predicate}"
            );
            assert_eq!(error.detail(), diagnostic["detail"].as_str());
            assert_eq!(error.hint(), diagnostic["hint"].as_str());
        }
    }
}
