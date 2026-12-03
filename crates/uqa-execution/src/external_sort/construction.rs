//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Construct the canonical input, spill record and output ordering before attaching a sort.

use super::{
    EnumComparisonState, MemoryReservation, PhysicalOrder, ProductionControl, RowSchema,
    SortComparisonDomain, SortKey,
};
use crate::ExpressionEvaluator;
use uqa_core::memory::ProductionVec;
use uqa_sql::SQLError;

pub(super) fn run_schema(
    source_width: usize,
    key_count: usize,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let width = source_width
        .checked_add(key_count)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| SQLError::Internal("external sort run width overflow".into()))?;
    // Payload and keys are read by physical slot. The ordinal identifies this sort's private run layout.
    RowSchema::with_trailing_internal_columns_with_control(
        width - 1,
        uqa_sql::ast::InternalRelationId::allocate(),
        [(None, None)],
        control,
    )
}

pub(super) struct SortLayout {
    pub(super) schema: RowSchema,
    pub(super) run_schema: RowSchema,
    pub(super) input_slots: Vec<usize>,
    pub(super) ordering: Vec<PhysicalOrder>,
    pub(super) comparison_states: Vec<EnumComparisonState>,
    pub(super) domain: SortComparisonDomain,
    pub(super) memory: Option<MemoryReservation>,
}

impl SortLayout {
    pub(super) fn new(
        source: &RowSchema,
        keys: &[SortKey],
        evaluator: &dyn ExpressionEvaluator,
        domain: SortComparisonDomain,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (schema, input_slots) = source.canonical_projection_with_control(control)?;
        let run_schema = run_schema(input_slots.len(), keys.len(), control)?;
        // Group equality is internal and cannot satisfy a SQL ORDER BY.
        let ordering_keys = if domain == SortComparisonDomain::SqlOrdering {
            keys
        } else {
            &[]
        };
        let mut ordering = ProductionVec::new(*control);
        for key in ordering_keys {
            let Some(order) = key.as_key_ref().physical_order(&schema) else {
                ordering = ProductionVec::new(*control);
                break;
            };
            ordering.push_produced(control.finish(order, control.empty_reservation())?)?;
        }
        let mut states = ProductionVec::new(*control);
        if evaluator
            .enum_labels()
            .is_some_and(uqa_sql::expr::enums::EnumLabelCatalog::has_enum_types)
        {
            for _ in ordering_keys {
                states.push_produced(
                    control.finish(EnumComparisonState::default(), control.empty_reservation())?,
                )?;
            }
        }
        let (comparison_states, comparison_memory) = states.finish()?.into_parts();
        let (ordering, ordering_memory) = ordering.finish()?.into_parts();
        let (input_slots, slots_memory) = input_slots.into_parts();
        Ok(Self {
            schema,
            run_schema,
            input_slots,
            ordering,
            comparison_states,
            domain,
            memory: control.combine(
                comparison_memory,
                control.combine(slots_memory, ordering_memory),
            ),
        })
    }
}
