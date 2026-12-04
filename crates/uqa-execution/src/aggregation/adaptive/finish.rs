//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Finalization for in-memory and spilled adaptive aggregate state.

use crate::aggregation::output::GroupOutputScope;
use crate::{PhysicalOperator, PhysicalRow, RowSchema};

use super::{
    AdaptiveAggregateSet, AggregateAccumulator, QueryExpressionContext, SQLError, SQLParam,
    SpillBuffer, Value,
};

impl AdaptiveAggregateSet {
    pub(in crate::aggregation) fn finish(
        mut self,
        context: &dyn QueryExpressionContext,
        output_schema: &RowSchema,
        params: &[SQLParam],
    ) -> Result<SpillBuffer, SQLError> {
        let result = (|| {
            if self.partials.is_none() {
                return self.finish_memory(context, output_schema, params);
            }
            self.flush_partial_groups()?;
            let partials = self
                .partials
                .take()
                .ok_or_else(|| SQLError::Internal("partial aggregate spill disappeared".into()))?;
            self.finish_spilled(context, output_schema, params, partials)
        })();
        super::super::state::with_cleanup(result, self.close())
    }

    fn finish_memory(
        &mut self,
        context: &dyn QueryExpressionContext,
        output_schema: &RowSchema,
        params: &[SQLParam],
    ) -> Result<SpillBuffer, SQLError> {
        if self.groups.is_empty() && self.group_by.is_empty() {
            self.ungrouped_index()?.ok_or_else(|| {
                SQLError::Internal("abandoned aggregate state cannot accept projected rows".into())
            })?;
        }
        let mut output = SpillBuffer::new(self.spill_budget);
        let mut pending = Vec::with_capacity(crate::batch::DEFAULT_BATCH_SIZE);
        let scope = GroupOutputScope {
            group_by: &self.group_by,
            subqueries: &self.subqueries,
        };
        for entry in &mut self.groups {
            if let Some(row) = super::super::output::finish_group(
                context,
                scope,
                &self.output_plan,
                std::mem::take(&mut entry.state.accumulators),
                &entry.key,
                output_schema.columns(),
                params,
            )? {
                super::super::output::push_output_row(
                    &mut output,
                    output_schema,
                    &mut pending,
                    row,
                )?;
            }
        }
        super::super::output::flush_output_rows(&mut output, output_schema, &mut pending)?;
        Ok(output)
    }

    fn decode_partial(
        &self,
        row: PhysicalRow,
    ) -> Result<(Vec<Value>, Vec<AggregateAccumulator>), SQLError> {
        let row = if self.order_group_values {
            row
        } else {
            let mut values = row.into_physical_values();
            values.pop();
            PhysicalRow::from_values(values)
        };
        let (key, mut accumulators) = super::super::partial_state::decode_partial_group(
            row,
            &self.aggregate_targets,
            self.accumulator_budget,
            self.group_types.len(),
        )?;
        for (accumulator, template) in accumulators.iter_mut().zip(&self.accumulator_templates) {
            template.restore_comparison(accumulator);
        }
        Ok((key, accumulators))
    }

    fn finish_spilled(
        &self,
        context: &dyn QueryExpressionContext,
        output_schema: &RowSchema,
        params: &[SQLParam],

        partials: SpillBuffer,
    ) -> Result<SpillBuffer, SQLError> {
        let enums = uqa_sql::expr::EngineHook::enum_labels(context);
        let mut sorted = super::merge_keys::sorted_partials(
            partials,
            self.partial_relation,
            &self.group_types,
            self.order_group_values,
            context.expression_evaluator(params)?,
            self.spill_budget,
        );
        sorted
            .open()
            .map_err(super::super::sort_fallback::exec_to_sql_error)?;
        let mut current_key: Option<Vec<Value>> = None;
        let mut current_accumulators = Vec::new();
        let mut output = SpillBuffer::new(self.spill_budget);
        let mut pending = Vec::with_capacity(crate::batch::DEFAULT_BATCH_SIZE);

        let scope = GroupOutputScope {
            group_by: &self.group_by,
            subqueries: &self.subqueries,
        };
        let execution = (|| -> Result<(), SQLError> {
            while let Some(batch) = sorted
                .next()
                .map_err(super::super::sort_fallback::exec_to_sql_error)?
            {
                for row in batch.rows {
                    let (key, accumulators) = self.decode_partial(row)?;
                    if current_key
                        .as_ref()
                        .map(|current| {
                            crate::relational::equal_bound_sort_key_values(
                                current,
                                &key,
                                &self.group_types,
                                &uqa_core::memory::ProductionControl::uncontrolled(),
                                enums,
                            )
                        })
                        .transpose()
                        .map_err(super::super::sort_fallback::exec_to_sql_error)?
                        .is_some_and(|equal| !equal)
                    {
                        finish_merged_group(
                            context,
                            scope,
                            &self.output_plan,
                            params,
                            output_schema,
                            &mut output,
                            &mut pending,
                            current_key.take().unwrap_or_default(),
                            std::mem::take(&mut current_accumulators),
                        )?;
                    }
                    if current_key.is_none() {
                        current_key = Some(key);
                        current_accumulators = accumulators;
                    } else {
                        for (target, source) in current_accumulators.iter_mut().zip(accumulators) {
                            super::super::partial_state::merge_accumulators(target, source, enums)?;
                        }
                    }
                }
            }
            if let Some(key) = current_key.take() {
                finish_merged_group(
                    context,
                    scope,
                    &self.output_plan,
                    params,
                    output_schema,
                    &mut output,
                    &mut pending,
                    key,
                    current_accumulators,
                )?;
            }
            super::super::output::flush_output_rows(&mut output, output_schema, &mut pending)
        })();
        let close = sorted
            .close()
            .map_err(super::super::sort_fallback::exec_to_sql_error);
        super::super::sort_fallback::combine_execution_and_close(
            execution,
            close,
            "partial aggregate sort",
        )?;
        Ok(output)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps execution context inputs aligned"
)]
fn finish_merged_group(
    context: &dyn QueryExpressionContext,
    scope: GroupOutputScope<'_>,
    output_plan: &super::super::output::AggregateOutputPlan,
    params: &[SQLParam],

    output_schema: &RowSchema,
    output: &mut SpillBuffer,
    pending: &mut Vec<PhysicalRow>,
    key: Vec<Value>,
    accumulators: Vec<AggregateAccumulator>,
) -> Result<(), SQLError> {
    if let Some(row) = super::super::output::finish_group(
        context,
        scope,
        output_plan,
        accumulators,
        &key,
        output_schema.columns(),
        params,
    )? {
        super::super::output::push_output_row(output, output_schema, pending, row)?;
    }
    Ok(())
}
