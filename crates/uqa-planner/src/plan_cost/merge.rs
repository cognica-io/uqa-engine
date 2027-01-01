//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cost an ordered unique index against a single row selected by another unique key.

use super::{limited_scan, PlanCost, SQLError, SourceStatistics, CPU_OPERATOR, CPU_TUPLE};

pub(crate) struct MergePath {
    pub ordered: PlanCost,
    pub join: PlanCost,
}

/// Keep the index child's full estimate. Only the parent benefits from
/// stopping as soon as the other input is exhausted.
pub(crate) fn merge_path(
    statistics: &dyn SourceStatistics,
    indexed: (&str, &str, u64),
    singleton: (&str, &str),
    mut sorted: PlanCost,
) -> Result<Option<MergePath>, SQLError> {
    let (relation, key, count) = indexed;
    let Some(table) = statistics.scan_columns(relation, key)? else {
        return Ok(None);
    };
    let Some(declaration) = table.columns.iter().find(|column| column.name == key) else {
        return Ok(None);
    };
    if !declaration.not_null
        || !declaration.not_null_validated
        || !uqa_sql::catalog::index::lookup::value_index_matches_column_order(declaration)
    {
        return Ok(None);
    }
    let Some(input) = statistics.heap_columns(singleton.0)? else {
        return Ok(None);
    };
    if !input.columns.iter().any(|column| {
        column.name == singleton.1
            && uqa_sql::catalog::index::lookup::value_index_matches_column_order(column)
    }) {
        return Ok(None);
    }
    let (start, end) = table
        .statistics
        .local(key)
        .zip(input.statistics.local(singleton.1))
        .and_then(|(outer, inner)| outer.merge_prefix(inner))
        .unwrap_or((0.0, 1.0));
    let ordered = limited_scan::full_scan(&table, count, Some(key), false)?;
    let tuples = ordered.rows.max(1.0);
    let scanned = (tuples * end).round_ties_even().max(1.0);
    let skipped = (tuples * start).round_ties_even().min(scanned);
    let per_row = (ordered.execution - ordered.startup) / tuples + CPU_OPERATOR;
    limited_scan::sort_cost(&mut sorted, 0.0);
    let rows = sorted.rows;
    let base = ordered.startup;
    let join = PlanCost {
        startup: sorted.startup + base + skipped * per_row,
        execution: sorted.execution + base + scanned * per_row + rows * (CPU_OPERATOR + CPU_TUPLE),
        rows,
        relations: ordered.relations + sorted.relations,
    };
    Ok(Some(MergePath { ordered, join }))
}
