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

fn relation_type(relation: &str, ids: &[serde_json::Value]) -> ColumnType {
    let oid = |i: usize| ids[i].as_str().unwrap().parse().unwrap();
    ColumnType::Composite(CompositeTypeReference {
        schema: "public".into(),
        name: relation.into(),
        relation_oid: oid(0),
        oid: oid(1),
        array_oid: oid(2),
    })
}

#[test]
fn quantified_sublinks_encode_the_selected_operators_and_parameters() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("quantified.json")).unwrap();
    let relation = "entries";
    let row = relation_type(relation, reference["relation_oids"].as_array().unwrap());
    let mut id = crate::ast::ColumnDef::nullable("id", ColumnType::Integer);
    id.attribute_number = Some(1);
    let mut label = crate::ast::ColumnDef::nullable("label", ColumnType::Text);
    label.attribute_number = Some(2);
    let columns = [id, label];
    let declared = ColumnTypeSchema::with_relation(&columns, relation, &row).unwrap();
    let physical = RowSchema::with_column_definitions(Some(relation), &columns)
        .with_relation_row_type(relation, row.clone())
        .unwrap();
    for schema in [&declared as &dyn ExpressionSchema, &physical] {
        let context = ExpressionContext {
            schema,
            domain_value: None,
            types: None,
            routines: &super::super::Routines,
        };
        for case in reference["membership"]
            .as_array()
            .unwrap()
            .iter()
            .chain(reference["other_operators"].as_array().unwrap())
        {
            let predicate = case["expression"].as_str().unwrap();
            let node =
                encoded(&context, predicate).unwrap_or_else(|error| panic!("{predicate}: {error}"));
            assert_eq!(node, case["node"].as_str().unwrap(), "{predicate}");
        }
    }
}

#[test]
fn stored_quantified_nodes_encode_the_bound_overload() {
    use crate::{ast::Expr, type_resolution::BinaryOperatorInput};
    use uqa_core::memory::ProductionControl;

    let schema = RowSchema::default();
    let context = ExpressionContext {
        schema: &schema,
        domain_value: None,
        types: None,
        routines: &super::super::Routines,
    };
    let Statement::Select(mut statement) =
        crate::compile("SELECT 1 OPERATOR(pg_catalog.<) ANY (SELECT 2)")
            .unwrap()
            .remove(0)
    else {
        panic!("SELECT expected")
    };
    let mut expression = statement.projections.remove(0).expr;
    let reference = context.check(&expression).unwrap().to_string();
    let Expr::QuantifiedSubquery { operator, test, .. } = &mut expression else {
        panic!("quantified operator expected")
    };
    let op = BinaryOperatorInput::from_parts(operator).unwrap();
    let control = ProductionControl::uncontrolled();
    let operand_type = ColumnType::Integer;
    let inputs = [&operand_type; 2];
    let entry = op.catalog_entry(inputs, &control).unwrap();
    *test = Some(Box::new(
        op.scalar_test(entry, inputs, None, &control)
            .unwrap()
            .into_uncontrolled()
            .unwrap(),
    ));
    operator[0] = "other_schema".into();
    let expected = reference.replace("pg_catalog", "other_schema");
    assert_ne!(reference, expected);
    assert_eq!(context.check(&expression).unwrap().to_string(), expected);
    let Expr::QuantifiedSubquery { test, .. } = &mut expression else {
        unreachable!()
    };
    *test = None;
    assert_eq!(
        context.check(&expression).unwrap_err().sqlstate(),
        Some("42883")
    );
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
    let row = relation_type(relation, ids);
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
