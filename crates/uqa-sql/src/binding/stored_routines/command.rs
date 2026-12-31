//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expose the routine dependencies of a bound mutation through the public query view.

use crate::plan::{
    empty_projection_block, empty_projection_query, CommandPlan, JoinExecutionStrategy,
    ProjectionPlan, QueryBlockPlan, QueryPlan, RelationalPlan, SourcePlan,
};
use crate::ScalarExpr;
use uqa_core::Value;

pub(super) fn bound_command_query(command: CommandPlan) -> Option<QueryPlan> {
    let placeholder = || ScalarExpr::Literal(Value::Int(1));
    let projections = command
        .syntax_expression_steps()
        .flatten()
        .map(|expr| match expr {
            ScalarExpr::Default => placeholder(),
            expr => expr.clone(),
        })
        .chain(std::iter::once_with(placeholder))
        .map(|expr| ProjectionPlan { expr, alias: None })
        .collect();

    let (ctes, from, subqueries) = match command {
        CommandPlan::Insert(plan) => {
            let from = plan.source.map(|body| SourcePlan::Subquery {
                captured_output: None,
                lateral: false,
                body,
                alias: Some("__uqa_catalog_statement_source".into()),
                column_aliases: Vec::new(),
            });
            (plan.ctes, from, plan.subqueries)
        }
        CommandPlan::Update(plan) => (
            plan.ctes,
            plan.source.map(|source| *source),
            plan.subqueries,
        ),
        CommandPlan::Delete(plan) => (
            plan.ctes,
            plan.source.map(|source| *source),
            plan.subqueries,
        ),
        CommandPlan::Merge(plan) => {
            let target = SourcePlan::Table {
                executable_query: None,
                scan_column_aliases: Vec::new(),
                bound_columns: None,
                name: plan.target,
                qualifier: plan.target_qualifier.into(),
                alias: plan.target_alias,
                column_aliases: Vec::new(),
                include_descendants: plan.include_descendants,
            };
            let from = SourcePlan::Join {
                comma: false,
                left: Box::new(target),
                right: plan.source,
                kind: crate::ast::JoinKind::Cross,
                on: None,
                using: None,
                natural: false,
                alias: None,
                column_aliases: Vec::new(),
                lateral: false,
                strategy: JoinExecutionStrategy::default(),
            };
            (plan.ctes, Some(from), plan.subqueries)
        }
        _ => return None,
    };
    Some(QueryPlan {
        ctes,
        relations_bound: true,
        root: RelationalPlan::QueryBlock(Box::new(QueryBlockPlan {
            projections,
            from,
            subqueries,
            ..empty_projection_block()
        })),
        ..empty_projection_query()
    })
}
