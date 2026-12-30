//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream an index interval for a requested order or a bounded range read.

use super::{
    AccessPathPlan, BoundSingleRelation, CTEScope, QueryBlockPlan, SQLError, SQLParam,
    SourceContext,
};
use crate::query::{index_candidates::IndexCandidates, indexed_filter::OrderedIndexRead};
use uqa_sql::{catalog::index::lookup::value_index_matches_column_order, retrieval::RetrievalExpr};

pub(in crate::query::block) struct OrderedRead<'a> {
    pub key: &'a str,
    pub descending: bool,
    pub read: OrderedIndexRead,
}

impl OrderedRead<'_> {
    pub(in crate::query::block) fn direction(&self) -> crate::PhysicalScanDirection {
        if self.descending {
            crate::PhysicalScanDirection::Backward
        } else {
            crate::PhysicalScanDirection::Forward
        }
    }
}

pub(in crate::query::block) fn ordered_read<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    statement: &QueryBlockPlan,
    bound: BoundSingleRelation<'a>,
    definition: &crate::catalog::CatalogTableSnapshot,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<Option<OrderedRead<'a>>, SQLError> {
    // A portal can stop pulling at any FETCH boundary even without a SQL LIMIT.
    let distinct_key = statement
        .distinct_scan_key()
        .filter(|_| statement.access.uses_operator_tree());
    if (statement.limit.is_none() && distinct_key.is_none() && !ctes.streams_command_progress())
        || !matches!(
            statement.access,
            AccessPathPlan::Row | AccessPathPlan::OperatorTree { .. }
        )
        || !statement.locking.is_empty()
        || ctes.lock_identities.emit
    {
        return Ok(None);
    }
    if statement
        .r#where
        .as_ref()
        .is_some_and(uqa_sql::semantics::contains_retrieval)
    {
        return Ok(None);
    }
    let requested = if let Some(key) = distinct_key {
        crate::order_expression_position(bound.schema, key)
            .and_then(|position| bound.schema.public_name(position))
            .map(|key| (key, false))
    } else if statement.order_by.is_empty() {
        // Either direction is valid. The same interval cursor can serve a
        // broad bound without collecting all matching row identities first.
        statement
            .limited_range_column()
            .and_then(|column| {
                crate::query::index_candidates::column_position(column, bound.schema)
            })
            .and_then(|position| bound.schema.public_name(position))
            .map(|key| (key, false))
    } else {
        crate::query::statement::directional_support::ordered_key(
            context.ctes.routines,
            statement,
            params,
            ctes,
            bound.schema,
            context.ctes.production_resources()?.control(),
        )?
    };
    let Some((key, descending)) = requested else {
        return Ok(None);
    };
    let Some(column) = definition.columns.iter().find(|column| column.name == key) else {
        return Ok(None);
    };
    if !value_index_matches_column_order(column) {
        return Ok(None);
    }
    let reads = context.scans.tables;
    let table = bound.relation.relation_name;
    if ctes.reads_command_overlay()
        && reads
            .command_overlay_changes(table)?
            .is_some_and(|changes| changes.has_changes())
    {
        return Ok(None);
    }
    let open = |predicate: &uqa_core::Predicate| -> Result<_, SQLError> {
        Ok(reads
            .ordered_value_index(table, key, predicate, descending)?
            .map(|read| OrderedRead {
                key,
                descending,
                read,
            }))
    };
    let Some(filter) = statement.r#where.as_ref() else {
        // A non-null column has no separate NULL bucket to merge before or after the range.
        return if column.not_null && column.not_null_validated {
            open(&uqa_core::Predicate::IsNotNull)
        } else {
            Ok(None)
        };
    };
    let candidates = IndexCandidates {
        reads,
        table,
        columns: &definition.columns,
        visible: &str::to_owned,
        params,
        command_visible: ctes.reads_command_overlay(),
        cancellation: &context.scans.runtime.cancellation_token(),
        bytes: context.scans.runtime.work_mem_bytes()?,
    };
    candidates.select_with(filter, &|tree| {
        let RetrievalExpr::Filter {
            field,
            predicate,
            source: None,
        } = tree
        else {
            return Ok(None);
        };
        if field != key {
            return Ok(None);
        }
        open(predicate)
    })
}
