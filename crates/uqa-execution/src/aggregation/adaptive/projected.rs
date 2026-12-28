//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed positional-row aggregation paths.

use crate::ProjectedRow;
use uqa_sql::expr::enums::EnumLabelCatalog;
use uqa_sql::expr::RowLookup;

use super::{
    AdaptiveAggregateSet, GroupLookup, QueryExpressionContext, SQLError, SQLParam,
    ScalarEvalContext, Value,
};

impl AdaptiveAggregateSet {
    pub(in crate::aggregation) fn accepts_cardinality(&self) -> bool {
        self.is_global()
            && self.statement_subqueries_are_empty()
            && self.projected_aggregate_plans.counts_rows()
    }

    pub(in crate::aggregation) fn consume_cardinality(
        &mut self,
        rows: usize,
    ) -> Result<(), SQLError> {
        if rows == 0 {
            return Ok(());
        }
        let rows = u64::try_from(rows).map_err(|_| super::super::transitions::count_overflow())?;
        let Some(index) = self.ungrouped_index()? else {
            return Ok(());
        };
        for state in &mut self.groups[index].state.accumulators {
            let super::super::accumulator::Transition::Count(count) = &mut state.transition else {
                return Err(SQLError::Internal(
                    "row count plan lost its count transition".into(),
                ));
            };
            super::super::transitions::add_count(count, rows)?;
        }
        self.finish_observation(index)
    }

    pub(in crate::aggregation) fn consume_projected_row(
        &mut self,
        context: &dyn QueryExpressionContext,
        row: &ProjectedRow<'_, '_>,
        params: &[SQLParam],
    ) -> Result<(), SQLError> {
        debug_assert!(self.subqueries.is_empty());
        let enums = uqa_sql::expr::EngineHook::enum_labels(context);
        let scalar = || {
            ScalarEvalContext::from_row_lookup(row, params)
                .with_row_schema(row.row_schema())
                .with_function_hook(context)
        };
        let Some(index) = self.group_for_row(row, enums, scalar)? else {
            return Ok(());
        };
        if self.projected_aggregate_plans.all_direct() {
            self.projected_aggregate_plans.observe_direct(
                &mut self.groups[index].state.accumulators,
                row,
                row.row_schema(),
                params,
                enums,
            )?;
        } else {
            self.observe_projected(index, row, &scalar())?;
        }
        self.finish_observation(index)
    }

    pub(super) fn group_for_row<'a, Row: RowLookup>(
        &mut self,
        row: &Row,
        enums: Option<&dyn EnumLabelCatalog>,
        context: impl FnOnce() -> ScalarEvalContext<'a>,
    ) -> Result<Option<usize>, SQLError> {
        if self.group_by.is_empty() {
            return self.ungrouped_index();
        }
        let (columns, text_pair) = match &self.group_input {
            super::GroupInput::Columns { columns, text_pair } => (columns, text_pair),
            super::GroupInput::Expressions(expressions) => {
                self.key_scratch.clear();
                let group_context = context().with_function_states(expressions.calls());
                for expression in expressions.iter() {
                    self.key_scratch
                        .push(crate::eval_scalar(expression, &group_context)?);
                }
                return self.evaluated_group_index(enums);
            }
        };
        let packed = match text_pair {
            Some(pair) => pair.key(row, enums)?,
            None => None,
        };
        let lookup = if let Some(key) = packed {
            if let Some(index) = self.indexes.packed.get(key) {
                return Ok(Some(index));
            }
            GroupLookup::Packed(key)
        } else {
            let (hash, index) = self.hashed_group(columns, row, enums)?;
            if index.is_some() {
                return Ok(index);
            }
            GroupLookup::Hash(hash)
        };
        let key = super::super::projected::group_key(columns, row, &Value::Null);
        self.insert_group(key, lookup)
    }

    fn hashed_group<Row: RowLookup>(
        &self,
        columns: &[super::super::projected::ProjectedGroupColumn],
        row: &Row,
        enums: Option<&dyn EnumLabelCatalog>,
    ) -> Result<(u64, Option<usize>), SQLError> {
        let hash = super::super::projected::group_hash(
            columns,
            &self.group_types,
            row,
            self.indexes.hashed.hasher(),
            enums,
        )
        .map_err(super::super::sort_fallback::exec_to_sql_error)?;
        let index = borrowed_group_index(
            &self.indexes.hashed,
            &self.groups,
            hash,
            columns,
            &self.group_types,
            row,
            enums,
        )?;
        Ok((hash, index))
    }

    pub(super) fn observe_projected<Row: RowLookup>(
        &mut self,
        index: usize,
        row: &Row,
        context: &ScalarEvalContext<'_>,
    ) -> Result<(), SQLError> {
        self.projected_aggregate_plans.observe(
            &mut self.groups[index].state.accumulators,
            &self.aggregate_targets,
            row,
            &(*context).with_function_states(self.aggregate_targets.calls()),
        )
    }
}

fn borrowed_group_index<Row: RowLookup>(
    group_index: &super::GroupIndex,
    groups: &[super::GroupEntry],
    hash: u64,
    columns: &[super::super::projected::ProjectedGroupColumn],
    types: &[crate::relational::SortKeyType],
    row: &Row,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> Result<Option<usize>, SQLError> {
    let Some(bucket) = group_index.get(&hash) else {
        return Ok(None);
    };
    for index in bucket {
        if super::super::projected::group_matches(columns, types, &groups[*index].key, row, enums)?
        {
            return Ok(Some(*index));
        }
    }
    Ok(None)
}
