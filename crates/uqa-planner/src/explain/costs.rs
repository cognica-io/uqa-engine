//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Explain the native cost model using SQL-owned output types without evaluating rows.

#[cfg(test)]
use crate::cardinality::type_width;
use crate::statement_planning::{estimate_scan_nodes, StatementStatisticsContext};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    binding::statements::StatementAnalysisContext,
    plan::UnifiedPlan,
    result::explain::{ExplainNodeEstimate, ExplainPlanEstimate},
    SQLError, SQLParam,
};

mod nodes;

pub fn estimate_plan(
    statistics: StatementStatisticsContext<'_>,
    analysis: &StatementAnalysisContext<'_>,
    body: &UnifiedPlan,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ExplainNodeEstimate>>, SQLError> {
    estimate_plan_for_scan(statistics, analysis, body, params, None, control)
}

/// Retain each direct scan boundary while its resolved physical input and
/// statement statistics still describe the same execution.
pub fn estimate_plan_for_scan(
    statistics: StatementStatisticsContext<'_>,
    analysis: &StatementAnalysisContext<'_>,
    body: &UnifiedPlan,
    params: &[SQLParam],
    scan: Option<&mut uqa_sql::result::explain::RelationScan>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ExplainNodeEstimate>>, SQLError> {
    control.check()?;
    let mut result = None;
    analysis.scopes.with_scope(&mut |scope| {
        control.check()?;
        let binding = scope.binding_context()?;
        let schema = match body {
            UnifiedPlan::Query(query) => Some(uqa_sql::binding::analyze_query_plan_schema(
                analysis.routines,
                query,
                params,
                &binding,
                None,
            )?),
            UnifiedPlan::Command(command) => uqa_sql::binding::analyze_prepared_command_schema(
                analysis.routines,
                command,
                params,
                &binding,
            )?,
        };
        result = Some(schema);
        Ok(())
    })?;
    let schema =
        result.ok_or_else(|| SQLError::Internal("EXPLAIN result analysis did not run".into()))?;
    let tree = estimate_scan_nodes(
        statistics,
        body,
        scan.as_deref().zip(schema.as_ref()),
        control,
    )?;
    let root_width = schema
        .as_ref()
        .map_or(Ok(0), |schema| row_width(schema, control))?;
    let mut output = ProductionVec::new(*control);
    for (index, node) in tree.nodes.iter().enumerate() {
        let width = if index == 0 {
            Some(root_width)
        } else {
            nodes::output_schema(node.input)
                .map(|schema| row_width(schema, control))
                .transpose()?
        };
        output.push_produced(nodes::capture(node, width, *control)?)?;
    }
    if let (Some(scan), Some(stages)) = (scan, tree.scan) {
        let mut parents = super::scans::parents(body, scan);
        if parents.next().is_some() {
            let mut children = ProductionVec::new(*control);
            let width = output.first().and_then(|node| node.estimate.width);
            for parent in parents {
                use super::scans::Parent;
                let cost = match parent {
                    Parent::Sort { .. } => stages.sorted,
                    Parent::LockRows => stages.locked,
                    Parent::Operation(_) => stages.operation,
                    Parent::Limit => None,
                }
                .ok_or_else(|| SQLError::Internal("missing physical scan estimate".into()))?;
                children.push_copy(nodes::estimate(cost, width))?;
            }
            let scan_width = tree
                .nodes
                .iter()
                .find(|node| {
                    node.parent == Some(0)
                        && matches!(
                            node.input,
                            crate::plan_cost::nodes::PlanCostInput::Source(_)
                        )
                })
                .and_then(|node| node.projected_width)
                .or(width);
            children.push_copy(nodes::estimate(stages.input, scan_width))?;
            scan.children = Some(children.finish()?);
        }
    }
    Ok(output.finish()?)
}

fn row_width(
    schema: &uqa_sql::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    crate::cardinality::projected_width(
        schema.column_types().iter().map(|ty| (None, ty.as_ref())),
        control,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_sql::ColumnType;

    #[test]
    fn row_widths_use_sql_widths_and_declared_bounds() {
        for (ty, expected) in [
            (ColumnType::SmallInteger, 2),
            (ColumnType::Integer, 4),
            (ColumnType::BigInteger, 8),
            (ColumnType::Real, 4),
            (ColumnType::DoublePrecision, 8),
            (ColumnType::TimeTz, 12),
            (ColumnType::Uuid, 16),
            (ColumnType::Text, 32),
            (ColumnType::Character(9), 40),
            (ColumnType::Varchar(Some(20)), 58),
            (ColumnType::Varchar(Some(10_000)), 516),
            (ColumnType::Bit(Some(17)), 11),
            (
                ColumnType::Numeric {
                    precision: Some(12),
                    scale: Some(2),
                },
                16,
            ),
            (ColumnType::Vector(1536), 6144),
        ] {
            assert_eq!(type_width(&ty), expected, "{ty:?}");
        }
    }
}
