//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog index candidates and physical scan costs.

use super::{operator_execution_error, PlanningResult, QueryOptimizer, RetrievalPlanningCatalog};
use crate::{query_optimizer::IndexScanCandidate, CostEstimator, OperatorKind};
use std::collections::BTreeMap;
use uqa_core::memory::ProductionSmallVec;
use uqa_operators::OperatorTree;
use uqa_sql::catalog::access_methods::{stored_index_method, BTREE};
use uqa_sql::SQLError;

/// Estimate only the selected equality. A complete unique key needs at most one candidate, independently of the cardinality of each component. A leading key restricts every branch of the residual disjunction.
pub fn estimate_equality_access(
    catalog: &dyn RetrievalPlanningCatalog,
    table: &str,
    field: &str,
    predicate: &uqa_core::Predicate,
    unique: bool,
) -> PlanningResult<Option<crate::LocalAccessEstimate>> {
    let candidates = if unique {
        1
    } else if let Some(rows) = catalog.value_index_cardinality(table, field, predicate)? {
        rows
    } else {
        return Ok(None);
    };
    estimate_equality_candidates(catalog, table, candidates)
}

/// Price all physical matches before any residual predicate or collision check.
pub fn estimate_equality_candidates(
    catalog: &dyn RetrievalPlanningCatalog,
    table: &str,
    candidates: usize,
) -> PlanningResult<Option<crate::LocalAccessEstimate>> {
    let output_rows = (candidates as f64).min(catalog.table_doc_count(table)? as f64);
    Ok(Some(crate::LocalAccessEstimate {
        output_rows,
        cost: CostEstimator::default().indexed_filter_cost(output_rows),
        paradigm: crate::AccessParadigm::Relational,
    }))
}

/// Index substitution compares posting counts with table size. Only an
/// intersection can use filter distributions to change the operand order.
#[derive(Debug, Default)]
pub(super) struct Candidates {
    pub scans: Vec<IndexScanCandidate>,
    pub compare_filters: bool,
}

pub(super) fn index_candidates(
    catalog: &dyn RetrievalPlanningCatalog,
    table: &str,
    tree: &OperatorTree,
    mut observed_rows: Option<&mut ProductionSmallVec<'_, [usize; 4]>>,
) -> PlanningResult<Candidates> {
    if table.is_empty()
        || !catalog
            .has_table(table)
            .map_err(|error| operator_execution_error("resolve index candidate table", error))?
    {
        return Ok(Candidates::default());
    }
    let resolved_table = catalog
        .resolve_table_name(table)
        .map_err(|error| operator_execution_error("resolve index candidate table", error))?
        .unwrap_or_else(|| table.to_string());
    let mut indexes_by_field = BTreeMap::new();
    let indexes = catalog
        .list_catalog_indexes()
        .map_err(|error| operator_execution_error("list index candidates", error))?;
    for index in indexes.iter() {
        if index.table_name != resolved_table
            || stored_index_method(&index.index_type) != Some(&BTREE)
        {
            continue;
        }
        let columns = uqa_sql::ast::IndexKey::read_stored_uncontrolled(&index.columns_json)
            .map_err(|error| {
                SQLError::Internal(format!(
                    "decode catalog index `{}` columns: {error}",
                    index.relation.qualified_name()
                ))
            })?;
        if let Some(field) = columns.first().and_then(uqa_sql::ast::IndexKey::column) {
            indexes_by_field
                .entry(field.to_string())
                .or_insert_with(|| index.relation.qualified_name());
        }
    }
    drop(indexes);

    let mut candidates = Candidates::default();
    tree.try_visit(&mut |node| {
        // A filter in a sibling branch cannot affect this comparison. Asking
        // for its distribution can trigger a full lazy ANALYZE in memory.
        if let OperatorTree::Intersect(terms) = node {
            if !candidates.compare_filters && QueryOptimizer::can_reorder_intersection(terms) {
                node.visit(&mut |input| {
                    candidates.compare_filters |= matches!(input, OperatorTree::Filter { .. });
                });
            }
        }
        let OperatorTree::Filter {
            field,
            predicate,
            source: None,
        } = node
        else {
            return Ok(());
        };
        let Some(index_name) = indexes_by_field.get(field) else {
            return Ok(());
        };
        let Some(cardinality) = catalog.value_index_cardinality(table, field, predicate)? else {
            return Ok(());
        };
        let scan_cost = CostEstimator::default()
            .estimate_unary(OperatorKind::IndexScan, cardinality as f64)
            .total();
        candidates.scans.push(IndexScanCandidate {
            index_name: index_name.clone(),
            table_name: table.to_string(),
            field: field.clone(),
            predicate: predicate.clone(),
            scan_cost,
        });
        if let Some(rows) = &mut observed_rows {
            rows.push(cardinality)?;
        }
        Ok::<(), SQLError>(())
    })?;
    Ok(candidates)
}
