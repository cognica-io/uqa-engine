//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PostgreSQL-compatible grouping-set preparation after input schema binding.

use crate::ast::ColumnType;
use crate::{RowSchema, ScalarExpr};
#[cfg(test)]
use uqa_core::Value;

use crate::{plan::QueryBlockPlan, FunctionTypeResolver, SQLError, SQLParam};

mod expressions;
pub use expressions::prepare_grouping_sets_with_control;
mod normalization;
mod preparation;
pub(crate) use preparation::group_slots;
mod production;
mod serialization;
pub(super) mod set_projection;
pub(crate) use production::{
    analyze_distinct_grouping_from, analyze_distinct_grouping_with_control,
};
mod names;
mod subqueries;
pub(crate) use names::{bind_grouping_items, resolve_grouping_expression_reference_with_control};
pub use names::{
    bind_grouping_names, bind_grouping_names_owned, grouping_output_name,
    resolve_grouping_expression,
};
pub(crate) use subqueries::visit_grouped_subqueries;
mod validation;
pub use validation::validate_grouped_expressions;
pub(crate) use validation::{
    validate_grouped_expressions_from, validate_grouped_expressions_with_inputs,
};
#[cfg(test)]
mod tests;

/// Resolve grouping names against the input before expanding output aliases and deduplicating `GROUP BY DISTINCT` sets. Equivalent qualified and unqualified columns share one identity without conflating expressions that `PostgreSQL` resolves to different operator inputs.
pub fn prepare_grouping_sets(
    engine: &dyn crate::routines::RoutineResolution,
    statement: &QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<Option<QueryBlockPlan>, SQLError> {
    let prepared = prepare_grouping_sets_with_control(
        engine,
        statement,
        schema,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    Ok(prepared.map(|block| {
        *block
            .into_uncontrolled()
            .expect("ordinary grouped query block")
    }))
}

/// Pre-optimization grouping identities. The stored SQL keeps its original DISTINCT clause and sets; this selection belongs only to its analyzed executable copy.
#[derive(Debug, Clone)]
pub struct AnalyzedGroupingSets {
    original_count: usize,
    retained: Vec<usize>,
}

impl AnalyzedGroupingSets {
    pub(crate) fn copy_with(
        &self,
        copying: &mut crate::plan::copy::Copying<'_>,
    ) -> Result<Self, SQLError> {
        Ok(Self {
            original_count: self.original_count,
            retained: copying.map(self.retained.iter(), |_, position| Ok(*position))?,
        })
    }

    /// Remove only sets that were equal before optimization, preserving multiplicity when distinct expressions later fold to the same value.
    pub fn apply(self, block: &mut QueryBlockPlan) -> Result<(), SQLError> {
        self.apply_with_retention(block, |sets, keep| {
            let mut index = 0;
            sets.retain(|_| {
                let retained = keep(index);
                index += 1;
                retained
            });
        })
    }

    pub(crate) fn apply_with_retention(
        self,
        block: &mut QueryBlockPlan,
        retain: impl FnOnce(&mut Vec<Vec<ScalarExpr>>, &mut dyn FnMut(usize) -> bool),
    ) -> Result<(), SQLError> {
        if !block.group_distinct || block.grouping_sets.len() != self.original_count {
            return Err(SQLError::Internal(
                "analyzed grouping selection lost its original sets".into(),
            ));
        }
        if !block.grouping_targets.is_empty() {
            let mut selected = self.retained.iter().copied().peekable();
            let mut index = 0;
            block.grouping_targets.retain(|_| {
                let keep = selected.next_if_eq(&index).is_some();
                index += 1;
                keep
            });
        }
        let mut retained = self.retained.into_iter().peekable();
        retain(&mut block.grouping_sets, &mut |index| {
            let keep = retained.peek() == Some(&index);
            if keep {
                retained.next();
            }
            keep
        });
        block.group_distinct = false;
        Ok(())
    }
}

pub(crate) fn analyze_distinct_grouping(
    engine: &dyn crate::routines::RoutineResolution,
    block: &QueryBlockPlan,
    schema: &RowSchema,
    outer: Option<&RowSchema>,
    params: &[SQLParam],
) -> Result<AnalyzedGroupingSets, SQLError> {
    analyze_distinct_grouping_with_control(
        engine,
        block,
        schema,
        outer,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .map_err(|_| SQLError::Internal("ordinary grouping selection owner".into()))
}

pub(crate) fn expression_identity(
    engine: &dyn FunctionTypeResolver,
    expression: &ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<production::GroupingKey<Vec<u8>>, SQLError> {
    use production::GroupingKey;

    let key = GroupingKey::new(
        engine,
        expression,
        schema,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    match key {
        GroupingKey::Position(slot) => Ok(GroupingKey::Position(slot)),
        GroupingKey::Expression(bytes) => bytes
            .into_uncontrolled()
            .map(GroupingKey::Expression)
            .map_err(|_| SQLError::Internal("ordinary grouping identity owner".into())),
    }
}

#[cfg(test)]
fn normalize_expression(
    engine: &dyn FunctionTypeResolver,
    expression: ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<ScalarExpr, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    normalization::Normalizer {
        engine,
        schema,
        params,
        control,
    }
    .normalize(crate::plan::OwnedScalarExpr::uncontrolled(expression))?
    .finish(&control)?
    .into_uncontrolled()
    .map_err(|_| SQLError::Internal("ordinary grouping normalization owner".into()))
}

fn input_requires_catalog(ty: &ColumnType) -> bool {
    match ty {
        ColumnType::Named(_)
        | ColumnType::Domain { .. }
        | ColumnType::Enum(_)
        | ColumnType::Composite(_)
        | ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regclass
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary
        | ColumnType::Regnamespace
        | ColumnType::Regrole
        | ColumnType::Regtype
        | ColumnType::Record
        | ColumnType::AnyArray => true,
        ColumnType::Array(element) => input_requires_catalog(element),
        _ => false,
    }
}

impl uqa_core::memory::ObserveAllocations for AnalyzedGroupingSets {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        let Self {
            original_count: _,
            retained,
        } = self;
        observer.child(retained)?;
        Ok(())
    }
}

pub(crate) fn ordinal(expression: &ScalarExpr, count: usize) -> Result<Option<usize>, SQLError> {
    let ScalarExpr::Literal(uqa_core::Value::Int(position)) = expression else {
        return Ok(None);
    };
    usize::try_from(*position)
        .ok()
        .and_then(|n| n.checked_sub(1))
        .filter(|index| *index < count)
        .map(Some)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "42P10".into(),
            message: format!("GROUP BY position {position} is not in select list"),
        })
}

/// Resolve an ordinal or output alias to its target entry. An input column
/// takes precedence over an output alias in a grouping clause.
pub(crate) fn target_position(
    routines: &dyn crate::routines::RoutineResolution,
    expression: &ScalarExpr,
    projections: &[crate::plan::ProjectionPlan],
    input: &RowSchema,
    params: &[SQLParam],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<usize>, SQLError> {
    if let Some(index) = ordinal(expression, projections.len())? {
        return Ok(Some(index));
    }
    use production::GroupingKey;
    let (selected, target) = names::resolve_grouping_reference(
        routines,
        expression,
        projections,
        input,
        None,
        params,
        control,
    )?;
    if target.is_some() {
        return Ok(target);
    }
    // A grouping expression without an explicit alias reuses the first
    // equivalent target, before simplification erases distinctions.
    let key = GroupingKey::new(routines, selected, input, params, control)?;
    for (index, projection) in projections.iter().enumerate() {
        control.check()?;
        if let Some(index) = GroupingKey::first_match(
            routines,
            &projection.expr,
            input,
            params,
            control,
            std::iter::once((index, &key)),
        )? {
            return Ok(Some(index));
        }
    }
    Ok(None)
}
