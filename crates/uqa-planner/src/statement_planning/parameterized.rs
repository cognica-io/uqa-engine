//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parameter-independent prepared-plan index costs over canonical catalog metadata.
use super::statistics::CatalogSourceStatistics;
use crate::{
    AccessParadigm, CardinalityEstimator, CostEstimator, LocalAccessEstimate, OperatorKind,
    RelationStats, SourceStatistics,
};
use uqa_sql::catalog::access_methods::{stored_index_method, BTREE};
use uqa_sql::{ast::BinaryOp, SQLError, ScalarExpr};
pub(super) fn parameterized_access(
    statistics: &CatalogSourceStatistics<'_, '_>,
    table: &str,
    predicate: &ScalarExpr,
) -> Result<Option<LocalAccessEstimate>, SQLError> {
    let Some(stats) = statistics.relation_statistics(table) else {
        return Ok(None);
    };
    let catalog = statistics.context.catalog;
    let resolved = catalog.resolved_table_name(table)?;
    let indexes = catalog.catalog_indexes()?;
    let mut fields = std::collections::BTreeSet::new();
    for index in indexes.iter() {
        if Some(&index.table_name) != resolved.as_ref()
            || stored_index_method(&index.index_type) != Some(&BTREE)
        {
            continue;
        }
        let definition =
            uqa_sql::catalog::index::stored::index_definition(index.definition_json.as_deref())
                .map_err(|error| {
                    SQLError::Internal(format!("payload serialization failed: {error}"))
                })?;
        // A parameter cannot establish a partial index's predicate at planning time.
        if !definition.state.valid() || definition.predicate.is_some() {
            continue;
        }
        let keys = uqa_sql::ast::IndexKey::read_stored_uncontrolled(&index.columns_json).map_err(
            |error| SQLError::Internal(format!("decode index columns for costing: {error}")),
        )?;
        if let Some(column) = keys.first().and_then(uqa_sql::ast::IndexKey::column) {
            fields.insert(column.to_string());
        }
    }
    drop(indexes);
    let costs = CostEstimator::default();
    let rows = stats.row_count as f64;
    let mut cost = costs.estimate_unary(OperatorKind::TableScan, rows).total()
        + costs.estimate_unary(OperatorKind::Filter, rows).total();
    let mut output_rows = rows
        * CardinalityEstimator::new()
            .scalar_selectivity_with_control(predicate, &stats, &statistics.production)?
            .raw();
    if let Some(candidate_rows) = index_rows(predicate, &stats, &fields, statistics, table)? {
        output_rows = output_rows.min(candidate_rows);
        let index_cost = costs
            .estimate_unary(OperatorKind::IndexScan, candidate_rows)
            .total()
            + costs
                .estimate_unary(OperatorKind::Filter, candidate_rows)
                .total();
        cost = cost.min(index_cost);
    }
    Ok(Some(LocalAccessEstimate {
        output_rows,
        cost,
        paradigm: AccessParadigm::Relational,
    }))
}

fn index_rows(
    expression: &ScalarExpr,
    stats: &RelationStats,
    fields: &std::collections::BTreeSet<String>,
    statistics: &CatalogSourceStatistics<'_, '_>,
    table: &str,
) -> Result<Option<f64>, SQLError> {
    let control = &statistics.production;
    control.check()?;
    if let ScalarExpr::And(items) = expression {
        let mut minimum: Option<f64> = None;
        for item in items {
            if let Some(rows) = index_rows(item, stats, fields, statistics, table)? {
                minimum = Some(minimum.map_or(rows, |previous| previous.min(rows)));
            }
        }
        return Ok(minimum);
    }
    let ScalarExpr::Binary { op, lhs, rhs } = expression else {
        return Ok(None);
    };
    if !matches!(
        op,
        BinaryOp::Equal
            | BinaryOp::Less
            | BinaryOp::LessEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterEqual
    ) {
        return Ok(None);
    }
    let ((ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. }, parameter)
    | (parameter, ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. })) =
        (lhs.as_ref(), rhs.as_ref())
    else {
        return Ok(None);
    };
    if !fields.contains(column.as_str())
        || !matches!(
            parameter,
            ScalarExpr::Param(_)
                | ScalarExpr::Literal(_)
                | ScalarExpr::TypedLiteral { .. }
                | ScalarExpr::RetainedLiteral(_)
        )
    {
        return Ok(None);
    }
    if *op == BinaryOp::Equal
        && statistics
            .context
            .catalog
            .lookup_column(table, column)?
            .is_some_and(|column| column.unique)
    {
        // The declared key bounds a probe even when its parameter has no value during planning.
        return Ok(Some((stats.row_count as f64).min(1.0)));
    }
    Ok(Some(
        stats.row_count as f64
            * CardinalityEstimator::new()
                .scalar_selectivity_with_control(expression, stats, control)?
                .raw(),
    ))
}
