//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `QueryExpressionContext` adapter selecting adaptive or sort aggregation per grouping set.

use super::analysis::{GroupingPlan, GroupingStrategy};
use super::{QueryBlockPlan, QueryExpressionContext, SQLError, SQLParam, SpillBuffer};
use crate::{AggregateExecutor, Batch, ExecResult, ProjectedRow, RowSchema};

enum AggregateSet {
    Adaptive(Box<super::adaptive::AdaptiveAggregateSet>),
    Sorted {
        plan: Box<GroupingPlan>,
        input: SpillBuffer,
        phase_budget: usize,
        optimistic: Option<Box<super::adaptive::AdaptiveAggregateSet>>,
    },
}

impl AggregateSet {
    /// A mixed aggregate finalizes the global transitions before reading
    /// the hash tables. A sorted rollup emits those totals at the end.
    /// Keep the relative order of both sets of transitions, including
    /// repeated empty sets, without a second output buffer.
    fn order_for_output(sets: &mut [Self]) {
        let hashed = sets.iter().all(|set| matches!(set, Self::Adaptive(_)));
        let mut first_group = 0;
        for index in 0..sets.len() {
            let global = match &sets[index] {
                Self::Adaptive(set) => set.is_global(),
                Self::Sorted { plan, .. } => plan.statement.group_by.is_empty(),
            };
            if global == hashed {
                sets[first_group..=index].rotate_right(1);
                first_group += 1;
            }
        }
    }

    fn close(&mut self) -> Result<(), SQLError> {
        match self {
            Self::Adaptive(set) => set.close(),
            Self::Sorted { optimistic, .. } => {
                optimistic.as_mut().map_or(Ok(()), |set| set.close())
            }
        }
    }
}

pub struct PhysicalAggregateExecutor<'a> {
    context: std::sync::Arc<dyn QueryExpressionContext + 'a>,
    params: &'a [SQLParam],

    input_row_schema: RowSchema,
    output_schema: RowSchema,
    output_budget: usize,
    outer: Option<super::AggregateOuterRow>,
    sets: Option<Vec<AggregateSet>>,
    cardinality_only: bool,
}

impl<'a> PhysicalAggregateExecutor<'a> {
    fn consume_adaptive(
        sets: &mut Option<Vec<AggregateSet>>,
        mut consume: impl FnMut(&mut super::adaptive::AdaptiveAggregateSet) -> Result<(), SQLError>,
    ) -> ExecResult<()> {
        let sets = sets
            .as_mut()
            .ok_or_else(|| crate::ExecError::Other("aggregate executor is closed".into()))?;
        for set in sets {
            let AggregateSet::Adaptive(set) = set else {
                return Err(crate::ExecError::Other(
                    "sort aggregate requires a materialized input".into(),
                ));
            };
            consume(set)?;
        }
        Ok(())
    }

    pub fn new(
        context: std::sync::Arc<dyn QueryExpressionContext + 'a>,
        statement: &QueryBlockPlan,
        params: &'a [SQLParam],

        input_schema: RowSchema,
        output_schema: RowSchema,
        work_mem_bytes: usize,
    ) -> Result<Self, SQLError> {
        Self::with_outer_scope(
            context,
            statement,
            params,
            input_schema,
            output_schema,
            work_mem_bytes,
            None,
        )
    }

    pub(crate) fn with_outer_scope(
        context: std::sync::Arc<dyn QueryExpressionContext + 'a>,
        statement: &QueryBlockPlan,
        params: &'a [SQLParam],
        input_schema: RowSchema,
        output_schema: RowSchema,
        work_mem_bytes: usize,
        outer: Option<super::AggregateOuterRow>,
    ) -> Result<Self, SQLError> {
        let runtime = context;
        let context = runtime.as_ref();
        let statements = grouping_set_statements(context, statement)?;
        let set_budget = (work_mem_bytes / statements.len().max(1)).max(1);
        let sets = statements
            .into_iter()
            .map(|(statement, relaxed)| {
                let mut support = uqa_sql::type_resolution::ComparisonKeySupport::default();
                for key in &statement.group_by {
                    if let Some(ty) =
                        crate::scalar_type_with_resolver(key, &input_schema, params, context)?
                    {
                        support.include(&ty, context)?;
                    }
                }
                support.require_implementation("GROUP BY")?;
                let plan =
                    GroupingPlan::compile(context, statement, relaxed, &input_schema, params)?;
                let strategy = plan.strategy(support.hashing);
                if strategy == GroupingStrategy::Adaptive {
                    return super::adaptive::AdaptiveAggregateSet::new(
                        context,
                        plan,
                        set_budget,
                        &input_schema,
                        params,
                        outer.as_ref(),
                    )
                    .map(|set| AggregateSet::Adaptive(Box::new(set)));
                }
                let phase_budget = (set_budget / 3).max(1);
                let optimistic = if strategy == GroupingStrategy::Optimistic {
                    Some(Box::new(
                        super::adaptive::AdaptiveAggregateSet::new_optimistic(
                            context,
                            plan.clone(),
                            (set_budget / 2).max(1),
                            phase_budget,
                            &input_schema,
                            params,
                            outer.as_ref(),
                        )?,
                    ))
                } else {
                    None
                };
                let input_budget = if optimistic.is_some() {
                    (set_budget / 2).max(1)
                } else {
                    phase_budget
                };
                Ok(AggregateSet::Sorted {
                    plan: Box::new(plan),
                    input: SpillBuffer::new(input_budget),
                    phase_budget,
                    optimistic,
                })
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        // The input contract belongs to the full plan. Check all grouping
        // sets before a source advances or any transition can change.
        let cardinality_only = !sets.is_empty()
            && sets
                .iter()
                .all(|set| matches!(set, AggregateSet::Adaptive(set) if set.accepts_cardinality()));
        Ok(Self {
            cardinality_only,
            context: runtime,
            params,

            input_row_schema: input_schema,
            output_schema,
            output_budget: (work_mem_bytes / 3).max(1),
            outer,
            sets: Some(sets),
        })
    }

    fn finish_set(&self, set: AggregateSet) -> Result<SpillBuffer, SQLError> {
        match set {
            AggregateSet::Adaptive(set) => {
                (*set).finish(self.context.as_ref(), &self.output_schema, self.params)
            }
            AggregateSet::Sorted {
                plan,
                input,
                phase_budget,
                optimistic,
            } => {
                if let Some(optimistic) = optimistic {
                    debug_assert!(!optimistic.is_abandoned());
                    drop(input);
                    return (*optimistic).finish(
                        self.context.as_ref(),
                        &self.output_schema,
                        self.params,
                    );
                }
                super::sort_fallback::aggregate_sorted_input(
                    self.context.as_ref(),
                    *plan,
                    input,
                    &self.input_row_schema,
                    &self.output_schema,
                    self.params,
                    phase_budget,
                    self.outer.as_ref(),
                )
            }
        }
    }
}

impl AggregateExecutor for PhysicalAggregateExecutor<'_> {
    fn consume(&mut self, batch: Batch) -> ExecResult<()> {
        let sets = self
            .sets
            .as_mut()
            .ok_or_else(|| crate::ExecError::Other("aggregate executor is closed".into()))?;
        for set in sets {
            match set {
                AggregateSet::Adaptive(set) => {
                    set.consume(self.context.as_ref(), &batch, self.params)?;
                }
                AggregateSet::Sorted {
                    input, optimistic, ..
                } => {
                    input.push(batch.clone())?;
                    if let Some(candidate) = optimistic.as_mut() {
                        candidate.consume(self.context.as_ref(), &batch, self.params)?;
                        if candidate.is_abandoned() {
                            *optimistic = None;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn supports_projected_rows(&self) -> bool {
        self.sets.as_ref().is_some_and(|sets| {
            sets.iter().all(|set| {
            matches!(set, AggregateSet::Adaptive(set) if set.statement_subqueries_are_empty())
        })
        })
    }

    fn supports_storage_borrowed_rows(&self) -> bool {
        self.sets.as_ref().is_some_and(|sets| {
            sets.iter().all(|set| {
            matches!(set, AggregateSet::Adaptive(set) if set.supports_storage_borrowed_rows())
        })
        })
    }

    fn accepts_cardinality(&self) -> bool {
        self.cardinality_only && self.sets.is_some()
    }

    fn consume_cardinality(&mut self, rows: usize) -> ExecResult<()> {
        if !self.cardinality_only {
            return Err(crate::ExecError::Other(
                "aggregate executor needs individual rows".into(),
            ));
        }
        Self::consume_adaptive(&mut self.sets, |set| set.consume_cardinality(rows))
    }

    fn consume_projected_row(&mut self, row: &ProjectedRow<'_, '_>) -> ExecResult<()> {
        Self::consume_adaptive(&mut self.sets, |set| {
            set.consume_projected_row(self.context.as_ref(), row, self.params)
        })
    }

    fn finish(&mut self) -> ExecResult<SpillBuffer> {
        let mut sets = self
            .sets
            .take()
            .ok_or_else(|| crate::ExecError::Other("aggregate executor is closed".into()))?;
        if sets.len() == 1 {
            let set = sets.pop().ok_or_else(|| {
                crate::ExecError::Other("aggregate grouping set disappeared".into())
            })?;
            return self.finish_set(set).map_err(Into::into);
        }

        AggregateSet::order_for_output(&mut sets);
        let mut output = SpillBuffer::new(self.output_budget);
        let mut expected_output_rows = 0usize;
        let mut remaining = sets.into_iter();
        let execution = (|| {
            for set in remaining.by_ref() {
                let mut set_output = self.finish_set(set)?;
                expected_output_rows = expected_output_rows
                    .checked_add(set_output.rows())
                    .ok_or_else(|| {
                        crate::ExecError::Other("aggregate output row count overflow".into())
                    })?;
                copy_output(&mut set_output, &mut output)?;
            }
            if output.rows() != expected_output_rows {
                return Err(crate::ExecError::Other(format!(
                    "aggregate output retained {} rows, expected {expected_output_rows}",
                    output.rows()
                )));
            }
            Ok(output)
        })();
        let mut close = Ok(());
        for mut set in remaining {
            close = super::state::with_cleanup(close, set.close());
        }
        crate::physical::with_cleanup(
            execution,
            close.map_err(Into::into),
            "close aggregate grouping sets",
        )
    }

    fn close(&mut self) -> ExecResult<()> {
        let Some(sets) = self.sets.take() else {
            return Ok(());
        };
        let mut result = Ok(());
        for mut set in sets {
            result = super::state::with_cleanup(result, set.close());
        }
        result.map_err(Into::into)
    }
}

fn grouping_set_statements(
    context: &dyn QueryExpressionContext,
    statement: &QueryBlockPlan,
) -> Result<Vec<(QueryBlockPlan, bool)>, SQLError> {
    let sets = if statement.grouping_sets.is_empty() {
        vec![(statement.clone(), false)]
    } else {
        statement
            .grouping_sets
            .iter()
            .enumerate()
            .map(|(index, _)| {
                uqa_sql::semantics::aggregates::select_grouping_set_at(context, statement, index)
                    .map(|active| (active, true))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(sets
        .into_iter()
        .map(|(mut statement, relaxed)| {
            statement.order_by.clear();
            statement.limit = None;
            statement.with_ties = false;
            statement.offset = None;
            (statement, relaxed)
        })
        .collect())
}

fn copy_output(source: &mut SpillBuffer, destination: &mut SpillBuffer) -> ExecResult<()> {
    let expected = source.rows();
    let mut copied = 0usize;
    for batch in source.drain()? {
        let batch = batch?;
        copied = copied
            .checked_add(batch.rows.len())
            .ok_or_else(|| crate::ExecError::Other("aggregate copied row count overflow".into()))?;
        destination.push(batch)?;
    }
    if copied != expected {
        return Err(crate::ExecError::Other(format!(
            "aggregate spill drain returned {copied} rows, expected {expected}"
        )));
    }
    Ok(())
}
