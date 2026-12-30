//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{plan::UnifiedPlan, SQLError};
use uqa_core::Value;

pub(super) fn one(sql: &str) -> UnifiedPlan {
    UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
}

const QUERY: &str = "SELECT (SELECT 1), (SELECT 2), (SELECT 3) UNION ALL SELECT 4, 5, 6";

#[test]
fn failed_rewrite_restores_each_scalar_arena_and_set_operand() {
    let mut plan = one(QUERY);
    let mut visited = 0;
    let mut completed = 0;
    let result = rewrite_with_arenas_and_metadata(
        &mut plan,
        &mut |expr, _| {
            if let ScalarExpr::Literal(value) = expr {
                visited += 1;
                if visited == 2 {
                    return Err(SQLError::Internal("unavailable input".into()));
                }
                *value = Value::Int(9);
            }
            Ok(())
        },
        &mut |_| {
            completed += 1;
            Ok(())
        },
    );
    assert!(matches!(result, Err(SQLError::Internal(message)) if message == "unavailable input"));
    assert_eq!((visited, completed), (2, 1));
    let mut expected = one(QUERY);
    let UnifiedPlan::Query(query) = &mut expected else {
        panic!("query")
    };
    let RelationalPlan::SetOp { left, .. } = &mut query.root else {
        panic!("set operation")
    };
    let RelationalPlan::QueryBlock(first) = &mut query_arena(&mut left.root)[0].root else {
        panic!("scalar input")
    };
    first.projections[0].expr = ScalarExpr::Literal(Value::Int(9));
    assert_eq!(
        serde_json::to_value(plan).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn metadata_follows_its_scalar_inputs_and_set_operands_once() {
    let mut plan = one(QUERY);
    let original = serde_json::to_value(&plan).unwrap();
    let mut order = Vec::new();
    rewrite_with_arenas_and_metadata(&mut plan, &mut |_, _| Ok(()), &mut |query| {
        order.push(match &query.root {
            RelationalPlan::QueryBlock(block) => (block.projections.len(), block.subqueries.len()),
            RelationalPlan::SetOp { .. } => (0, 0),
            RelationalPlan::Values { .. } => panic!("unexpected VALUES"),
        });
        Ok(())
    })
    .unwrap();
    assert_eq!(order, [(1, 0), (1, 0), (1, 0), (3, 3), (3, 0), (0, 0)]);
    assert_eq!(serde_json::to_value(plan).unwrap(), original);
}
