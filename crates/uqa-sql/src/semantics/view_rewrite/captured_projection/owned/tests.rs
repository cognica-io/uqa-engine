//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{ast::FunctionBinding, plan::ExpressionPlan, ColumnType, FunctionTypeResolver};
use std::collections::BTreeMap;

struct Routines;
impl FunctionTypeResolver for Routines {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}
impl crate::routines::RoutineResolution for Routines {}

#[test]
fn captured_system_attributes_bind_bare_qualified_and_correlated_names() {
    let source = captured_source_schema();
    let raw = InternalRelationId::allocate();
    let control = ProductionControl::uncontrolled();
    let schema = input_schema(&source, raw, &control).unwrap();
    let rewrite = metadata_rewrite(&schema, raw, &control).unwrap();
    let context = crate::binding::fixture::empty_binding_context();
    for (sql, expected) in [
        ("SELECT tableoid", 1),
        ("SELECT items.tableoid", 1),
        ("SELECT xmin", 1),
        ("SELECT (SELECT items.xmin)", 1),
        ("SELECT ctid", 1),
        ("SELECT (SELECT items.ctid)", 1),
        (
            "SELECT (SELECT tableoid FROM (VALUES (7)) local(tableoid))",
            0,
        ),
    ] {
        let crate::plan::UnifiedPlan::Query(query) =
            crate::plan::UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
        else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(mut block) = query.root else {
            panic!("block")
        };
        let mut expression = ExpressionPlan {
            scalar: block.projections.remove(0).expr,
            subqueries: block.subqueries,
        };
        let budget = uqa_core::memory::MemoryBudget::new(1 << 20);
        let token = uqa_core::CancellationToken::new();
        let control = uqa_core::memory::ProductionControl::new(&budget, &token, &token);
        let owned = crate::binding::bind_expression_plan_routines_for_storage_owned(
            &Routines,
            expression.copy_for_rewrite(&control).unwrap(),
            &[],
            context.copy_with_control(&control).unwrap(),
            &schema,
            &control,
        )
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
        let owned = owned.finish(&control).unwrap();
        crate::binding::bind_expression_plan_routines_for_storage(
            &Routines,
            &mut expression,
            &[],
            &context,
            &schema,
        )
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
        check_binding(owned, &expression, &budget, sql);
        let rewritten = rewrite
            .bind_expression_owned(expression.copy_for_rewrite(&control).unwrap(), &control)
            .unwrap()
            .finish(&control)
            .unwrap();
        rewrite.bind_expression(&mut expression);
        check_binding(rewritten, &expression, &budget, sql);
        // Apply deferred names at the scalar query's lexical boundary without changing local columns.
        for query in &mut expression.subqueries {
            let RelationalPlan::QueryBlock(block) = &mut query.root else {
                panic!("scalar block")
            };
            let local = block
                .from
                .as_ref()
                .map(|source| {
                    crate::binding::analyze_source_plan_schema(
                        &Routines,
                        source,
                        &[],
                        &context,
                        None,
                    )
                    .unwrap()
                })
                .unwrap_or_default();
            **block =
                crate::semantics::view_rewrite::resolve_outer_rewrites(block, &local).into_owned();
        }
        let mut inputs = 0;
        let mut visit = |expression: &ScalarExpr| {
            expression.visit(&mut |node| {
                if let ScalarExpr::InternalColumn(column) = node {
                    assert_eq!(column.relation(), raw);
                    assert!(column.attribute() >= source.len());
                    inputs += 1;
                }
            });
        };
        visit(&expression.scalar);
        for query in &expression.subqueries {
            query.visit_scalar_expressions(&mut visit);
        }
        assert_eq!(inputs, expected, "{sql}");
    }
}

fn check_binding(
    owned: Produced<ExpressionPlan>,
    expression: &ExpressionPlan,
    budget: &uqa_core::memory::MemoryBudget,
    sql: &str,
) {
    assert_eq!(
        serde_json::to_value(&*owned).unwrap(),
        serde_json::to_value(expression).unwrap(),
        "{sql}"
    );
    drop(owned);
    assert_eq!(budget.used(), 0, "{sql}");
}

fn captured_source_schema() -> RowSchema {
    let crate::Statement::CreateTable(table) = crate::compile("CREATE TABLE items(id integer)")
        .unwrap()
        .remove(0)
    else {
        panic!("table")
    };
    let mut context = crate::binding::fixture::empty_binding_context();
    context.catalog = crate::binding::fixture::catalog(BTreeMap::from([(
        crate::RelationIdentity::new("public", "items"),
        crate::binding::fixture::table_definition(table.columns),
    )]));
    let crate::plan::UnifiedPlan::Query(query) =
        crate::plan::UnifiedPlan::lower(crate::compile("SELECT * FROM items").unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("block")
    };
    crate::binding::analyze_source_plan_schema(
        &Routines,
        block.from.as_ref().unwrap(),
        &[],
        &context,
        None,
    )
    .unwrap()
}
