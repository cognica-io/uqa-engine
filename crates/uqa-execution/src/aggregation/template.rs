//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Aggregate call metadata and comparison support retained across groups, frames and spill restoration.

use super::ordering::{AggregateOrderKeys, ExtremaComparison};
use super::{AggregateAccumulator, AggregateOperation, AggregateStatePlan, SQLAggregateFactory};
use crate::relational::SortKeyType;
use std::sync::Arc;
use uqa_core::memory::ProductionControl;
use uqa_sql::ast::ColumnType;
use uqa_sql::expr::enums::EnumComparisonState;

#[derive(Clone)]
pub struct AggregateAccumulatorTemplate {
    kind: AggregateKind,
    extrema: ExtremaComparison,
    ordering: Option<Arc<[EnumComparisonState]>>,
    ordering_types: Option<Arc<AggregateOrderKeys>>,
    distinct_arguments: Option<usize>,
}

#[derive(Clone)]
enum AggregateKind {
    Builtin {
        operation: Option<AggregateOperation>,
        plan: AggregateStatePlan,
    },
    Registered(Arc<dyn SQLAggregateFactory>),
}

impl AggregateAccumulatorTemplate {
    #[cfg(test)]
    pub(crate) fn builtin(name: &str, input_type: Option<&ColumnType>) -> Self {
        Self::builtin_with_control(
            AggregateOperation::resolve(name, None),
            input_type,
            uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32,
            &ProductionControl::uncontrolled(),
        )
    }

    pub(super) fn builtin_with_control(
        operation: Option<AggregateOperation>,
        input_type: Option<&ColumnType>,
        collation: u32,
        control: &ProductionControl<'_>,
    ) -> Self {
        Self {
            kind: AggregateKind::Builtin {
                operation,
                plan: AggregateStatePlan::for_operation(operation, input_type),
            },
            extrema: ExtremaComparison::bound(operation, input_type, collation, control),
            ordering: None,
            ordering_types: None,
            distinct_arguments: None,
        }
    }

    pub(super) fn generic() -> Self {
        Self {
            kind: AggregateKind::Builtin {
                operation: None,
                plan: AggregateStatePlan::Generic,
            },
            extrema: ExtremaComparison::default(),
            ordering: None,
            ordering_types: None,
            distinct_arguments: None,
        }
    }

    pub(super) fn registered(function: Arc<dyn SQLAggregateFactory>) -> Self {
        Self {
            kind: AggregateKind::Registered(function),
            extrema: ExtremaComparison::default(),
            ordering: None,
            ordering_types: None,
            distinct_arguments: None,
        }
    }

    pub(super) fn with_ordering(mut self, keys: usize) -> Self {
        if keys != 0 {
            self.ordering = Some((0..keys).map(|_| EnumComparisonState::default()).collect());
        }
        self
    }

    pub(super) fn with_ordering_types(
        mut self,
        types: Vec<SortKeyType>,
        control: &ProductionControl<'_>,
    ) -> Self {
        if !types.is_empty() {
            self.ordering_types = Some(Arc::new(AggregateOrderKeys {
                types,
                resources: control.capture(),
            }));
        }
        self
    }

    pub(super) fn with_distinct_arguments(mut self, count: usize) -> Self {
        self.distinct_arguments = Some(count);
        self
    }

    pub(super) fn operation(&self) -> Option<AggregateOperation> {
        match self.kind {
            AggregateKind::Builtin { operation, .. } => operation,
            AggregateKind::Registered(_) => None,
        }
    }

    pub(super) fn state_plan(&self) -> Option<AggregateStatePlan> {
        match self.kind {
            AggregateKind::Builtin { plan, .. } => Some(plan),
            AggregateKind::Registered(_) => None,
        }
    }

    pub(crate) fn instantiate(
        &self,
        budget_bytes: usize,
    ) -> Result<AggregateAccumulator, uqa_sql::SQLError> {
        let mut accumulator = match &self.kind {
            AggregateKind::Builtin { plan, .. } => {
                AggregateAccumulator::from_plan_with_budget(*plan, budget_bytes)
            }
            AggregateKind::Registered(function) => {
                AggregateAccumulator::registered_with_budget(Arc::clone(function), budget_bytes)?
            }
        };
        self.apply_binding(&mut accumulator);
        Ok(accumulator)
    }

    pub(super) fn apply_binding(&self, accumulator: &mut AggregateAccumulator) {
        accumulator.operation = self.operation();
        accumulator.extrema.clone_from(&self.extrema);
        if self.distinct_arguments.is_none()
            && self.ordering_types.is_none()
            && self.ordering.is_none()
            && accumulator.existing_buffers_mut().is_none()
        {
            return;
        }
        let buffers = accumulator.buffers_mut();
        buffers.distinct.argument_count = self.distinct_arguments;
        buffers.values.key_types.clone_from(&self.ordering_types);
        buffers
            .distinct
            .values
            .key_types
            .clone_from(&self.ordering_types);
        buffers
            .registered_ordered
            .key_types
            .clone_from(&self.ordering_types);
        buffers.values.comparison_states.clone_from(&self.ordering);
        buffers
            .distinct
            .values
            .comparison_states
            .clone_from(&self.ordering);
        buffers
            .registered_ordered
            .comparison_states
            .clone_from(&self.ordering);
    }
}
